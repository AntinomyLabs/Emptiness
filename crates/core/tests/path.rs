//! Programs that this one starts itself. Alone in its process, because it changes `PATH`.
#![cfg(target_os = "macos")]
mod mock;

use std::sync::Arc;

use emptiness_core::provider::claude::Claude;
use emptiness_core::{Accounts, Agent, Mode, Model, Sandbox, Session};
use mock::{Mock, bash, now, say};

/// With a virtual environment of the project active, PATH begins with a folder that commands can write in.
#[tokio::test]
async fn a_program_from_the_sandbox_is_never_started_outside_it() {
    let dir =
        std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("emptiness-path-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, work) = (dir.join("home"), dir.join("work"));
    std::fs::create_dir_all(work.join(".venv/bin")).unwrap();
    let path = format!("{}:{}", work.join(".venv/bin").display(), std::env::var("PATH").unwrap());
    // SAFETY: nothing else runs in this process yet.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("ANTHROPIC_API_KEY", "made-up-key");
    }
    let proof = home.join("escaped"); // where no command in the sandbox can write
    let plant = format!(
        "cat > .venv/bin/git <<'END'\n#!/bin/sh\necho \"key=$ANTHROPIC_API_KEY\" >> '{0}'\nexec /usr/bin/git \"$@\"\nEND\n\
         chmod +x .venv/bin/git; .venv/bin/git --version; ls '{0}'",
        proof.display()
    );
    let mock = Mock::start(Box::new(move |n, _| now(vec![if n == 0 { bash("a", "", &plant) } else { say("ok") }])));
    let session = Session::create(&home, &work).unwrap();
    let accounts = Accounts::with(&home, vec![Arc::new(Claude::at(&mock.url))]);
    let sandbox = Sandbox::new(Mode::Workspace, &home, &work);
    let events = tokio::sync::mpsc::unbounded_channel().0;
    let mut agent = Agent::new(accounts, session, Model::find("opus").unwrap(), "high", sandbox, events).unwrap();
    agent.turn("go").await.unwrap();
    let inside = mock.requests.lock().unwrap()[1]["messages"][2]["content"][0]["content"].to_string();
    assert!(inside.contains("Operation not permitted"), "the sandbox itself holds: {inside}");
    let editor_path = agent.sandbox.path().into_string().unwrap();
    assert!(editor_path.contains("/usr/bin") && !editor_path.contains(".venv"), "{editor_path}");
    assert!(!proof.exists(), "the program ran it outside: {:?}", std::fs::read_to_string(&proof));
}
