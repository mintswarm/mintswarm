//! `mintswarm-server setup app-report`, the built binary: for every creation step and every state
//! it has, stdout is exactly the model's render of the same report, the one source `setup apps`
//! prints from too; an unknown step or state, a state foreign to the step, a missing fact the
//! outcome needs and a missing `--name` exit 2 with nothing on stdout; and the subcommand reads no
//! stdin.

use std::io::Read as _;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use mintswarm_github::app_creation::{Facts, Report, STEPS, State, render};

const NAME: &str = "mintswarm-dev-keeper";

/// The facts every case passes, as options and as the model takes them.
fn facts() -> (Vec<String>, Facts) {
    let options = [
        ("--name", NAME),
        ("--owner", "mintswarm"),
        ("--web", "https://github.test"),
        ("--id", "5874301"),
        ("--status", "422"),
        ("--field", "permission:contents=read"),
        ("--field", "event:push=none"),
        (
            "--page-file",
            "/home/x/.config/mintswarm/create-mintswarm-dev-keeper.html",
        ),
        ("--page-url", "http://127.0.0.1:8765/"),
        ("--rerun", "MSW_APP_CONFIG=x store-credentials.sh bot-id"),
        (
            "--recover",
            "store-credentials.sh envoy mintswarm-dev-keeper --app-id 5874301",
        ),
        (
            "--cleanup",
            "MSW_KEY_STORE=file key-store.sh delete svc Iv1",
        ),
        ("--detail", "the listener stopped"),
    ];
    let args = options
        .iter()
        .flat_map(|(option, value)| [(*option).to_owned(), (*value).to_owned()])
        .collect();
    let mut facts = Facts::new(NAME);
    facts.owner = Some("mintswarm".to_owned());
    facts.web = "https://github.test".to_owned();
    facts.id = Some(5_874_301);
    facts.status = Some(422);
    facts.fields = vec![
        "permission:contents=read".to_owned(),
        "event:push=none".to_owned(),
    ];
    facts.page_file = Some("/home/x/.config/mintswarm/create-mintswarm-dev-keeper.html".to_owned());
    facts.page_url = Some("http://127.0.0.1:8765/".to_owned());
    facts.rerun = Some("MSW_APP_CONFIG=x store-credentials.sh bot-id".to_owned());
    facts.recover =
        Some("store-credentials.sh envoy mintswarm-dev-keeper --app-id 5874301".to_owned());
    facts.cleanup = Some("MSW_KEY_STORE=file key-store.sh delete svc Iv1".to_owned());
    facts.detail = Some("the listener stopped".to_owned());
    (args, facts)
}

/// Runs `setup app-report` with `args`, its stdin a pipe that stays open, and gives what it
/// wrote; a run still going after 30 seconds, as one that waits on stdin would be, fails.
fn app_report(args: &[String]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mintswarm-server"))
        .args(["setup", "app-report"])
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cannot run mintswarm-server");
    let stdin = child.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the child can be waited on") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("setup app-report {args:?} did not exit with its stdin open");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(stdin);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_end(&mut stdout)
        .expect("stdout reads");
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_end(&mut stderr)
        .expect("stderr reads");
    Output {
        status,
        stdout,
        stderr,
    }
}

#[test]
fn every_step_and_state_prints_the_model_s_render() {
    let (options, facts) = facts();
    for step in STEPS {
        for state in State::all(step) {
            let mut args = vec![step.id().to_owned(), state.id().to_owned()];
            args.extend(options.iter().cloned());
            let output = app_report(&args);
            let expected = render(&Report::new(step, state, facts.clone()).expect("a report"));
            assert_eq!(
                output.status.code(),
                Some(0),
                "{step} {}: {}",
                state.id(),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
            assert!(output.stderr.is_empty(), "{step} {}", state.id());
        }
    }
}

#[test]
fn the_web_address_defaults_to_github() {
    let output = app_report(&[
        "conversion".to_owned(),
        "spent".to_owned(),
        "--name".to_owned(),
        NAME.to_owned(),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let expected = render(
        &Report::new(
            mintswarm_github::app_creation::Step::Conversion,
            State::parse("spent").expect("a state"),
            Facts::new(NAME),
        )
        .expect("a report"),
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    assert!(
        expected.contains("https://github.com/settings/apps/"),
        "{expected}"
    );
}

#[test]
fn a_bad_id_a_foreign_state_or_a_missing_fact_exits_2() {
    let name = ["--name".to_owned(), NAME.to_owned()];
    let cases: [(&[&str], &str); 5] = [
        (&["nope", "done"], "no step"),
        (&["conversion", "nope"], "no state"),
        (&["form", "spent"], "has no state spent"),
        (&["conversion", "refused"], "needs --status"),
        (&["bot-user", "not-found"], "needs --rerun"),
    ];
    for (words, said) in cases {
        let mut args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        args.extend(name.iter().cloned());
        let output = app_report(&args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{words:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{words:?}");
        assert!(stderr.contains(said), "{words:?}: {stderr}");
    }
    let output = app_report(&["manifest".to_owned(), "done".to_owned()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--name"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
