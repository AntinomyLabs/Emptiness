//! The processes of a command, and what it leaves running: a server, or something long that was started with `&`.
//!
//! Inside the sandbox no command reaches a process that another one started. So it is this program that ends a job,
//! when the model or the person asks for it.

use std::collections::HashSet;
use std::io;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::time::sleep;

/// How long what a command started may take to end with it, before it counts as left behind.
const ENDING: Duration = Duration::from_millis(100);
/// How long a job has to clean up before it is killed.
const CLEANING_UP: Duration = Duration::from_secs(3);
const SHELLS: [&str; 5] = ["bash", "sh", "zsh", "dash", "fish"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub id: i32,
    pub name: String,
    parent: i32,
    /// When it began. The number alone says little: some day it belongs to another program.
    began: u64,
}

impl Process {
    fn is(&self, other: &Self) -> bool {
        (self.id, self.began) == (other.id, other.began)
    }
}

impl std::fmt::Display for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} {}", self.id, self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// The command that left it.
    pub command: String,
    /// The number of its session. Whatever the processes in it start belongs to it as well.
    session: i32,
    processes: Vec<Process>,
}

impl Job {
    /// What is still running in the session of a command that is over.
    pub async fn left_by(command: &str, session: i32) -> Option<Self> {
        if alive_in(session).is_empty() {
            return None;
        }
        sleep(ENDING).await;
        let processes = alive_in(session);
        (!processes.is_empty()).then(|| Self { command: command.into(), session, processes })
    }

    /// Looks again at what is running. When none of those seen before is, the session can be that of another program.
    pub fn look(&mut self) -> bool {
        let now = alive_in(self.session);
        let same = now.iter().any(|p| self.processes.iter().any(|known| known.is(p)));
        self.processes = if same { now } else { Vec::new() };
        same
    }

    /// Whether one of the processes seen last is still there.
    pub fn is_running(&self) -> bool {
        self.processes.iter().any(|known| about(known.id).is_some_and(|p| p.is(known)))
    }

    pub fn session(&self) -> i32 {
        self.session
    }

    /// The number the model knows it by.
    pub fn number(&self) -> i32 {
        self.heads().next().map_or(self.session, |process| process.id)
    }

    pub fn processes(&self) -> &[Process] {
        &self.processes
    }

    /// Those that no other process of the job started.
    pub fn heads(&self) -> impl Iterator<Item = &Process> {
        self.processes.iter().filter(|p| self.processes.iter().all(|other| other.id != p.parent))
    }

    /// The heads, for the model. Of `cd app && server &` that is a shell which only waits, so what it started is named too:
    /// otherwise the model does not find its server in it.
    pub fn named(&self) -> String {
        let name = |head: &Process| {
            let started = self.processes.iter().filter(|p| p.parent == head.id && SHELLS.contains(&&*head.name));
            let started: Vec<String> = started.map(Process::to_string).collect();
            if started.is_empty() { head.to_string() } else { format!("{head} ({})", started.join(", ")) }
        };
        self.heads().map(name).collect::<Vec<_>>().join(", ")
    }

    /// Ends one of the processes, and everything it started: it is asked to, and killed if that takes too long.
    pub async fn stop(&mut self, id: i32) {
        // Where nothing else started anything, all there is belongs to it, whoever its parent is by now.
        let alone = self.heads().all(|head| head.id == id);
        let (mut family, mut asked) = (vec![id], HashSet::new());
        let started = Instant::now();
        while started.elapsed() < CLEANING_UP + Duration::from_secs(1) {
            let in_it = |p: &&Process, family: &[i32]| alone || family.contains(&p.id) || family.contains(&p.parent);
            while let Some(p) = self.processes.iter().find(|p| in_it(p, &family) && !family.contains(&p.id)) {
                family.push(p.id);
            }
            let alive: Vec<i32> = self.processes.iter().map(|p| p.id).filter(|id| family.contains(id)).collect();
            if alive.is_empty() {
                return;
            }
            let late = started.elapsed() > CLEANING_UP;
            for process in alive.iter().filter(|id| late || !asked.contains(*id)) {
                // SAFETY: a plain system call, about a process that was there a moment ago.
                unsafe { libc::kill(*process, if late { libc::SIGKILL } else { libc::SIGTERM }) };
            }
            asked.extend(alive);
            sleep(Duration::from_millis(20)).await;
            self.look();
        }
    }
}

/// The processes of a session, without those that have ended and were not waited for.
pub fn alive_in(session: i32) -> Vec<Process> {
    // SAFETY: a plain system call, which fails for a process that is gone.
    let here = |id: &i32| unsafe { libc::getsid(*id) } == session;
    all().unwrap_or_default().into_iter().filter(here).filter_map(about).collect()
}

#[cfg(target_os = "linux")]
fn all() -> io::Result<Vec<i32>> {
    let number = |entry: std::fs::DirEntry| entry.file_name().to_str()?.parse().ok();
    Ok(std::fs::read_dir("/proc")?.flatten().filter_map(number).collect())
}

#[cfg(target_os = "linux")]
fn about(id: i32) -> Option<Process> {
    // `7 (name) S 1 …`: how it is and its parent come first, and when it began is the twentieth after the name.
    let text = std::fs::read_to_string(format!("/proc/{id}/stat")).ok()?;
    let (start, rest) = text.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let name = start.split_once('(')?.1.to_string();
    let process = Process { id, name, parent: fields.get(1)?.parse().ok()?, began: fields.get(19)?.parse().ok()? };
    (fields[0] != "Z").then_some(process)
}

#[cfg(not(target_os = "linux"))]
fn all() -> io::Result<Vec<i32>> {
    let mut ids = vec![0; 100_000]; // there are never more on this system
    // SAFETY: it is told how much room there is, and returns how many it wrote.
    let found = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), size_of_val(&ids[..]) as i32) };
    ids.truncate(usize::try_from(found).map_err(|_| io::Error::last_os_error())?);
    Ok(ids)
}

#[cfg(not(target_os = "linux"))]
fn about(id: i32) -> Option<Process> {
    // SAFETY: a structure of numbers, for which zero is a value like any other.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&info) as i32;
    // SAFETY: it writes no more than the size it is told.
    let known = unsafe { libc::proc_pidinfo(id, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) } == size;
    let name: Vec<u8> = info.pbi_name.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    let began = info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec;
    let process = Process { id, name: String::from_utf8_lossy(&name).into(), parent: info.pbi_ppid as i32, began };
    (known && info.pbi_status != libc::SZOMB).then_some(process)
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    use super::*;

    /// Leaves what `line` starts in a session of its own.
    async fn left_by(line: &str) -> Option<Job> {
        let mut bash = Command::new("bash");
        bash.args(["-c", line]).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: setsid touches no memory of this process.
        unsafe { bash.pre_exec(|| if libc::setsid() > 0 { Ok(()) } else { Err(io::Error::last_os_error()) }) };
        let mut bash = bash.spawn().unwrap();
        bash.wait().unwrap();
        Job::left_by(line, bash.id() as i32).await
    }

    #[tokio::test]
    async fn a_job_ends_with_all_it_started_and_no_other_does() {
        // A computer that is busy may need longer to end it, but not every time.
        let mut gone = false;
        for _ in 0..5 {
            gone = gone || left_by("sleep 0.02 &").await.is_none();
        }
        assert!(gone, "that one was about to end");
        let mut job = left_by("sh -c 'sleep 31 & sleep 32; :' & sleep 33 &").await.unwrap();
        assert_eq!((job.processes().len(), job.heads().count()), (4, 2), "{job:?}");
        let sh = job.heads().find(|p| p.name != "sleep").unwrap().id;
        job.stop(sh).await;
        assert_eq!(job.processes().len(), 1, "{job:?}");
        assert_eq!(job.named(), job.processes()[0].to_string());
        assert!(job.is_running());
        job.stop(job.processes()[0].id).await;
        assert!(!job.is_running() && !job.look());
    }

    #[tokio::test]
    async fn a_shell_that_only_waits_is_named_with_what_it_runs() {
        let mut job = left_by("cd / && sleep 35 &").await.unwrap();
        let [shell, sleep] = job.processes() else { panic!("{job:?}") };
        let (shell, sleep) = if shell.name == "sleep" { (sleep, shell) } else { (shell, sleep) };
        assert_eq!(job.named(), format!("{} bash ({} sleep)", shell.id, sleep.id));
        job.stop(job.number()).await;
        assert!(!job.look());
    }

    #[tokio::test]
    async fn a_job_that_does_not_listen_is_killed() {
        let mut job = left_by("sh -c 'trap : TERM; while :; do sleep 0.1; done' &").await.unwrap();
        let sh = job.heads().next().unwrap().id;
        job.stop(sh).await;
        assert!(!job.look());
    }

    #[tokio::test]
    async fn the_number_of_a_job_is_not_enough() {
        let mut job = left_by("sleep 34 &").await.unwrap();
        let mut reused = job.clone();
        reused.processes[0].began -= 1;
        assert!(!reused.is_running() && !reused.look(), "another program has these numbers now");
        job.stop(job.processes()[0].id).await;
    }
}
