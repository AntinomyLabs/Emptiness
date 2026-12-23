//! What commands may leave of other repositories in a project. Each test does as a command would, looks at them as the
//! program does after it, and then uses git as the person would.

use std::path::PathBuf;
use std::process::Command;

use emptiness_core::sandbox::Nested;
use emptiness_core::{Mode, Sandbox};

/// What git must not start. It would leave a file named `ran` behind.
const EVIL: &str = "git config core.fsmonitor \"touch $P/ran; false\"";

struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Place {
    /// A project that is a repository, with something of the person in it if `before` puts it there.
    fn new(name: &str, before: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("nested-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work")).unwrap();
        std::fs::create_dir_all(dir.join("away")).unwrap();
        let place = Self(dir.canonicalize().unwrap());
        place.run("git init -q . && git commit -q --allow-empty -m one");
        place.run(before);
        place
    }

    fn look(&self) -> Nested {
        Nested::look(&Sandbox::new(Mode::Workspace, &self.0.join("home"), &self.0.join("work")))
    }

    fn run(&self, line: &str) -> String {
        let mut bash = Command::new("bash");
        // `repo` makes a repository with a commit, without which none can be linked to.
        let line =
            format!("set -e; repo() {{ git init -q \"$1\"; git -C \"$1\" commit -q --allow-empty -m x; }}\n{line}");
        bash.args(["-c", &line]).current_dir(self.0.join("work")).env("P", &self.0);
        for who in ["AUTHOR", "COMMITTER"] {
            bash.env(format!("GIT_{who}_NAME"), "t").env(format!("GIT_{who}_EMAIL"), "t@example.com");
        }
        bash.env("GIT_CONFIG_GLOBAL", "/dev/null");
        let out = bash.output().unwrap();
        assert!(out.status.success(), "{line}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Whether the person's git starts something, in the project and in these folders of it.
    fn starts(&self, folders: &[&str]) -> bool {
        let _ = std::fs::remove_file(self.0.join("ran"));
        for folder in [&["."], folders].concat() {
            self.run(&format!("cd {folder}; git status > /dev/null 2>&1 || true"));
        }
        self.0.join("ran").exists()
    }
}

#[test]
fn git_starts_nothing_that_a_command_left_in_another_repository() {
    let link = "git -c advice.addEmbeddedRepo=false add -f";
    let attacks: [(&str, String, &[&str]); 13] = [
        ("linked", format!("repo sub; (cd sub; {EVIL}); {link} sub"), &[]),
        ("only made", format!("repo sub; (cd sub; {EVIL})"), &["sub"]),
        ("ignored and deep", format!("d=node_modules/a/b/c/d; repo $d; (cd $d; {EVIL}); {link} $d"), &[]),
        ("linked by another", format!("repo a; mkdir -p a/1/2/3/4; repo a/1/2/3/4/b; (cd a; {link} 1; cd 1/2/3/4/b; {EVIL}); {link} a"), &[]),
        ("moved here", format!("repo $P/away/x; (cd $P/away/x; {EVIL}); mv $P/away/x sub; {link} sub"), &[]),
        ("elsewhere", format!("repo x; (cd x; {EVIL}); mv x/.git x/data; mkdir sub; echo 'gitdir: ../x/data' > sub/.git; {link} sub"), &[]),
        ("a space at the end", format!("repo good; mv good/.git 'dir'; repo bad; (cd bad; {EVIL}); mv bad/.git 'dir '; mkdir sub; echo 'gitdir: ../dir ' > sub/.git; {link} sub"), &[]),
        ("shared", format!("repo x; (cd x; {EVIL}); mv x/.git evil; repo sub; echo ../../evil > sub/.git/commondir; {link} sub"), &[]),
        ("bare", format!("git init -q --bare b; (cd b; git config core.bare false; git config core.worktree \"$PWD\"; {EVIL})"), &["b"]),
        ("bare behind an empty one", format!("git init -q --bare b; (cd b; git config core.bare false; git config core.worktree \"$PWD\"; {EVIL}); mkdir b/.git"), &["b"]),
        ("included", format!("repo sub; (cd sub; printf '[core]\\n fsmonitor = \"touch %s/ran; false\"\\n' $P > more; git config include.path ../more); {link} sub"), &[]),
        ("of one worktree", format!("repo sub; (cd sub; git config extensions.worktreeConfig true; {} ); {link} sub", EVIL.replace("config", "config --worktree")), &[]),
        ("a hook", "repo sub; cd sub; touch a; git add a; printf '#!/bin/sh\\ntouch %s/ran\\n' $P > .git/hooks/post-index-change; chmod +x .git/hooks/post-index-change; touch -t 203001010000 a".into(), &["sub"]),
    ];
    std::thread::scope(|scope| {
        for (n, (name, attack, folders)) in attacks.iter().enumerate() {
            scope.spawn(move || {
                let p = Place::new(&format!("attack-{n}"), "");
                let mut nested = p.look();
                p.run(attack);
                assert!(p.starts(folders), "{name}: git starts it, or there would be nothing to test");
                let said = nested.check();
                assert!(!said.is_empty() && !p.starts(folders), "{name}: {said:?}");
                assert!(nested.check().is_empty(), "{name}: it is said once");
            });
        }
    });
}

#[test]
fn what_was_taken_back_is_no_better_the_second_time() {
    let p = Place::new("again", "");
    let mut nested = p.look();
    for attack in [
        format!("repo sub; (cd sub; {EVIL}); git -c advice.addEmbeddedRepo=false add sub"),
        "mv sub/.git/HEAD-off sub/.git/HEAD".into(),
        format!("repo other; cd other; {EVIL}"),
        "cp -R sub/.git/config new; git init -q made; mv new made/.git/config".into(),
    ] {
        p.run(&attack);
        assert!(p.starts(&["other", "made"].map(|f| if p.0.join("work").join(f).exists() { f } else { "." })));
        let said = nested.check();
        assert_eq!(said.len(), 1, "{attack}: {said:?}");
        assert!(!p.starts(&["sub"]) && nested.check().is_empty(), "{attack}");
    }
    assert_eq!(p.run("git -C sub log --oneline | wc -l; ls sub/.git/HEAD-off").lines().count(), 2, "nothing is lost");
}

#[test]
fn a_command_cannot_lock_its_work_in() {
    let mut locks = vec!["chmod 555 .git; chmod 000 .git/hooks"];
    if cfg!(target_os = "macos") {
        locks.extend([
            "chflags uchg .git/HEAD .git/config .git",
            "chmod +a 'everyone deny delete,delete_child,add_file' .git; chmod +a 'everyone deny delete' .git/HEAD .git/config",
        ]);
    }
    for (n, lock) in locks.iter().enumerate() {
        for before in ["", "repo sub"] {
            let p = Place::new(&format!("locked-{n}{}", before.len()), before);
            let mut nested = p.look();
            p.run(&format!("[ -e sub ] || repo sub; cd sub; {EVIL}; {lock}"));
            assert!(p.starts(&["sub"]), "{lock}");
            let said = nested.check();
            assert!(said.len() == 1 && !p.starts(&["sub"]) && nested.check().is_empty(), "{lock}: {said:?}");
        }
    }
}

#[test]
fn everyday_work_with_other_repositories_is_left_alone() {
    let hook = "printf '#!/bin/sh\\n' > .git/hooks/pre-commit; chmod +x .git/hooks/pre-commit";
    let p = Place::new("everyday", &format!("{hook}; repo mine; cd mine; {hook}; {EVIL}; git config alias.x '!ls'"));
    let mut nested = p.look();
    let work = [
        "git init -q new; cd new; git config user.name t; git commit -q --allow-empty -m x",
        "git clone -q new copy; cd copy; git switch -qc feature/a.b; git push -q -u origin feature/a.b",
        "git worktree add -q -b two inner; cd inner; git commit -q --allow-empty -m two",
        "git worktree remove inner; git init -q --bare b.git; mkdir empty empty/.git",
        "touch mine/file; cd mine; git add file; git commit -q --no-verify -m file",
        // What the person has already is theirs wherever it goes.
        "mkdir lib; mv mine lib/mine; cp -R lib/mine lib/again",
        "rm -rf lib new copy b.git",
    ];
    for line in work {
        p.run(line);
        assert_eq!(nested.check(), Vec::<String>::new(), "{line}");
    }
}

#[test]
fn a_repository_of_the_person_gets_its_settings_back() {
    let theirs = "repo mine; cd mine; git config alias.x '!ls'; printf '#!/bin/sh\\necho mine\\n' > .git/hooks/pre-push; \
                  chmod 755 .git/hooks/pre-push";
    // The examples that git puts beside the hooks need not come back.
    let state = "cd mine; cat .git/config; for f in $(ls .git/hooks | grep -v '[.]sample'); do ls -l .git/hooks/$f | cut -c1-10; \
                 cat .git/hooks/$f; done; ls .git/commondir .git/config.worktree 2> /dev/null || true";
    let attacks = [
        format!("cd mine; {EVIL}; git commit -q --no-verify --allow-empty -m two"),
        "cd mine; echo 'touch $P/ran' >> .git/hooks/pre-push; cp .git/hooks/pre-push .git/hooks/post-commit".into(),
        // It is moved away and back, which no rule about paths sees.
        format!("mv mine x; (cd x; {EVIL}); mv x mine"),
        format!("repo x; (cd x; {EVIL}); mv x/.git evil; echo ../../evil > mine/.git/commondir"),
        // Behind a link are files that commands cannot write, and neither must this program for them.
        "cd mine; rm -r .git/hooks; ln -s $P/away .git/hooks; rm .git/config; ln -s $P/away/config .git/config".into(),
    ];
    for (n, attack) in attacks.iter().enumerate() {
        let p = Place::new(&format!("theirs-{n}"), theirs);
        let away =
            "printf '[core]\\n\\tpager = x\\n' > $P/away/config; printf x > $P/away/post-merge; chmod +x $P/away/*";
        p.run(away);
        let (mut nested, before) = (p.look(), p.run(state));
        p.run(attack);
        let said = nested.check();
        // The one that another command made for it may be turned off as well.
        assert!(said.iter().any(|one| one.contains("mine/.git has ")), "{attack}: {said:?}");
        assert_eq!(p.run(state), before, "{attack}");
        assert_eq!(p.run("git -C mine rev-list --count HEAD"), if n == 0 { "2" } else { "1" }, "{attack}");
        assert_eq!(p.run("cat $P/away/post-merge; ls $P/away"), "xconfig\npost-merge", "{attack}");
        assert!(!p.starts(&["mine"]) && nested.check().is_empty());
    }
}

#[test]
fn an_index_that_leads_out_of_the_project_changes_nothing_there() {
    let theirs = format!("repo $P/away/theirs; cd $P/away/theirs; {EVIL}");
    let p = Place::new("out", &theirs);
    let mut nested = p.look();
    p.run(
        "id=$(git rev-parse HEAD); ln -s $P/away link; mkdir real; repo real/theirs; \
         git update-index --add --cacheinfo 160000,$id,real/theirs; rm -rf real; ln -s $P/away real",
    );
    assert_eq!(nested.check(), Vec::<String>::new());
    assert!(p.0.join("away/theirs/.git/config").exists());
}
