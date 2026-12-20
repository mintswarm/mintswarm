//! The runner config: its bounds, defaults and unknown keys.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{
    DEFAULT_GITHUB_API, DEFAULT_WALL_CLOCK, RunnerConfig, Stage, load_runner_config,
};
use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::retry::RetryPolicy;

#[test]
fn poll_interval_bounds() {
    for seconds in [9, 61, 0] {
        let text = format!("poll_interval: {seconds}\n");
        let error = load_runner_config(&text).expect_err("out of bounds");
        assert_eq!(error.path(), "poll_interval", "{seconds}: {error}");
    }
    for value in ["true", "30.5", "'30'"] {
        let text = format!("poll_interval: {value}\n");
        let error = load_runner_config(&text).expect_err("not whole seconds");
        assert_eq!(error.path(), "poll_interval", "{value}: {error}");
    }
    for seconds in [10, 30, 60] {
        let text = format!("poll_interval: {seconds}\n");
        let config = load_runner_config(&text).expect("within bounds");
        assert_eq!(config.poll_interval(), Duration::from_secs(seconds));
    }
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.poll_interval(), Duration::from_secs(30));
}

#[test]
fn runner_unknown_key_names_path() {
    let error =
        load_runner_config("wall_clock: {plan: 60, lint: 5}\n").expect_err("an unknown stage");
    assert_eq!(error.path(), "wall_clock.lint", "{error}");
    let error = load_runner_config("extra: 1\n").expect_err("an unknown key");
    assert_eq!(error.path(), "extra", "{error}");
}

#[test]
fn runner_defaults() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.workers(), 1);
    for stage in Stage::ALL {
        assert_eq!(config.wall_clock(stage), Duration::from_secs(3600));
    }
    assert_eq!(DEFAULT_WALL_CLOCK, Duration::from_secs(3600));

    let config = load_runner_config("workers: 4\nwall_clock: {implement: 7200, gates: 90.5}\n")
        .expect("loads");
    assert_eq!(config.workers(), 4);
    assert_eq!(
        config.wall_clock(Stage::Implement),
        Duration::from_secs(7200)
    );
    assert_eq!(
        config.wall_clock(Stage::Gates),
        Duration::from_millis(90_500)
    );
    assert_eq!(config.wall_clock(Stage::Review), DEFAULT_WALL_CLOCK);
}

#[test]
fn runner_values_rejected() {
    for (text, path) in [
        ("workers: 0\n", "workers"),
        ("workers: true\n", "workers"),
        ("wall_clock: {plan: 0}\n", "wall_clock.plan"),
        ("wall_clock: {plan: 1e-300}\n", "wall_clock.plan"),
        ("wall_clock: {plan: '60'}\n", "wall_clock.plan"),
        ("wall_clock: [plan]\n", "wall_clock"),
        ("[workers]\n", ""),
    ] {
        let error = load_runner_config(text).expect_err(text);
        assert_eq!(error.path(), path, "{text}: {error}");
    }
}

#[test]
fn github_retry_defaults_bounds_and_unknown_keys() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.github_retry(), RetryPolicy::default());

    let config = load_runner_config("github_retry: {attempts: 6, total: 300}\n").expect("loads");
    let policy = config.github_retry();
    assert_eq!(policy.attempts, 6);
    assert_eq!(policy.total, Duration::from_secs(300));
    assert_eq!(policy.base_delay, RetryPolicy::default().base_delay);
    assert_eq!(policy.max_delay, RetryPolicy::default().max_delay);

    let config = load_runner_config(
        "github_retry: {attempts: 1, base_delay: 0.5, max_delay: 0.5, total: 2}\n",
    )
    .expect("loads");
    assert_eq!(
        config.github_retry(),
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_millis(500),
            total: Duration::from_secs(2),
        }
    );

    for (retry, path) in [
        ("{attempts: 0}", "github_retry.attempts"),
        ("{attempts: 1.5}", "github_retry.attempts"),
        ("{attempts: 4294967296}", "github_retry.attempts"),
        ("{base_delay: 0}", "github_retry.base_delay"),
        ("{max_delay: '20'}", "github_retry.max_delay"),
        ("{total: -1}", "github_retry.total"),
        ("{base_delay: 5, max_delay: 2}", "github_retry.max_delay"),
        // A base delay above the default cap needs a cap of its own.
        ("{base_delay: 30}", "github_retry.max_delay"),
        ("{retries: 3}", "github_retry.retries"),
        ("[attempts]", "github_retry"),
    ] {
        let text = format!("github_retry: {retry}\n");
        let error = load_runner_config(&text).expect_err(&text);
        assert_eq!(error.path(), path, "{text}: {error}");
    }
}

#[test]
fn loads_an_empty_mapping_with_defaults() {
    for text in ["{}", "{}\n", "# A runner config.\n{}\n"] {
        let config = load_runner_config(text).expect(text);
        assert_eq!(config.workers(), 1, "{text}");
        assert_eq!(config.poll_interval(), Duration::from_secs(30), "{text}");
        for stage in Stage::ALL {
            assert_eq!(config.wall_clock(stage), DEFAULT_WALL_CLOCK, "{text}");
        }
        assert_eq!(config.github_retry(), RetryPolicy::default(), "{text}");
    }
}

#[test]
fn rejects_the_removed_directory_key() {
    // Built in two halves so that a search for the removed key finds no live use of it.
    let key = concat!("state", "_dir");
    let text = format!("{key}: /var/lib/mintswarm\n");
    let error = load_runner_config(&text).expect_err("a removed key");
    assert_eq!(error.path(), key, "{error}");
}

#[test]
fn gate_settings_accepted_and_rejected() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.gate_slots(), None);
    assert_eq!(config.gate_wait(), None);
    for n in [1u32, 8, 1800] {
        let config = load_runner_config(&format!("gate_slots: {n}\ngate_wait: {n}\n"))
            .expect("a positive integer");
        assert_eq!(config.gate_slots().map(|slots| slots.get()), Some(n));
        assert_eq!(config.gate_wait(), Some(Duration::from_secs(u64::from(n))));
    }
    for key in ["gate_slots", "gate_wait"] {
        for value in ["0", "-1", "true", "'4'", "2.5", "abc"] {
            let text = format!("{key}: {value}\n");
            let error = load_runner_config(&text).expect_err("not a positive integer");
            assert_eq!(error.path(), key, "{value}: {error}");
        }
        let text = format!("{key}: {}\n", u64::MAX);
        let error = load_runner_config(&text).expect_err("too large");
        assert_eq!(error.path(), key, "{error}");
    }
    let week = RunnerConfig::MAX_GATE_WAIT.as_secs();
    assert_eq!(week, 604_800);
    let config = load_runner_config(&format!("gate_wait: {week}\n")).expect("the longest wait");
    assert_eq!(config.gate_wait(), Some(RunnerConfig::MAX_GATE_WAIT));
    let error = load_runner_config(&format!("gate_wait: {}\n", week + 1)).expect_err("too long");
    assert_eq!(error.path(), "gate_wait", "{error}");
}

#[test]
fn embedding_model_dir_is_optional_and_kept_as_written() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.embedding_model_dir(), None);
    for path in [
        "models/bge-small-en-v1.5",
        "./models/../models/bge",
        "/opt/models/bge-small-en-v1.5",
        "/no/such/directory/anywhere",
    ] {
        let text = format!("{}: '{path}'\n", RunnerConfig::EMBEDDING_MODEL_DIR);
        let config = load_runner_config(&text).expect(path);
        assert_eq!(
            config.embedding_model_dir(),
            Some(std::path::Path::new(path))
        );
    }
}

#[test]
fn embedding_model_dir_must_be_a_non_empty_path() {
    for value in ["''", "7", "[models]", "null"] {
        let text = format!("embedding_model_dir: {value}\n");
        let error = load_runner_config(&text).expect_err(value);
        assert_eq!(error.path(), "embedding_model_dir", "{value}: {error}");
    }
}

#[test]
fn plane_address_is_optional_and_kept_as_written() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.plane_address(), None);
    for url in [
        "http://127.0.0.1:50051",
        "http://localhost",
        "https://plane.example.com/",
        "http://[::1]:9",
        "https://plane.example.com:443/runner",
    ] {
        let text = format!("{}: '{url}'\n", RunnerConfig::PLANE_ADDRESS);
        let config = load_runner_config(&text).expect(url);
        assert_eq!(config.plane_address(), Some(url));
    }
}

#[test]
fn plane_address_must_be_an_http_url_with_a_host() {
    for value in [
        "''",
        "7",
        "[http://127.0.0.1]",
        "null",
        "'ftp://127.0.0.1'",
        "'grpc://127.0.0.1:9'",
        "'127.0.0.1:9'",
        "'http://'",
        "'https:///path'",
        "'http://:9'",
        "'http://[]:9'",
        "'http://user@:9'",
        "'http://127.0.0.1 :9'",
    ] {
        let text = format!("plane_address: {value}\n");
        let error = load_runner_config(&text).expect_err(value);
        assert_eq!(error.path(), "plane_address", "{value}: {error}");
    }
}

#[test]
fn runner_id_and_audience_are_optional_and_kept_as_written() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.runner_id(), None);
    assert_eq!(config.audience(), None);
    let text = format!(
        "{}: \"runner-7\"\n{}: \"https://plane.example.com/runner \"\n",
        RunnerConfig::RUNNER_ID,
        RunnerConfig::AUDIENCE
    );
    let config = load_runner_config(&text).expect("loads");
    assert_eq!(config.runner_id(), Some("runner-7"));
    assert_eq!(config.audience(), Some("https://plane.example.com/runner "));
}

#[test]
fn runner_id_and_audience_must_be_non_empty_single_line_strings() {
    for key in [RunnerConfig::RUNNER_ID, RunnerConfig::AUDIENCE] {
        for value in ["''", "7", "[runner]", "null", "\"a\\nb\"", "\"a\\rb\""] {
            let text = format!("{key}: {value}\n");
            let error = load_runner_config(&text).expect_err(value);
            assert_eq!(error.path(), key, "{key}: {value}: {error}");
        }
    }
}

/// The `git` values the grammar refuses, as criterion 2 of #1481 lists them.
const REFUSED_GIT: [&str; 7] = [
    "https://git.example.test",
    "git.example.test/x",
    "user@git.example.test",
    "git.example.test:0",
    "git.example.test:70000",
    "-git.example.test",
    "git example.test",
];

#[test]
fn without_github_the_runner_reaches_github() {
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.github_api(), "https://api.github.com");
    assert_eq!(config.github_api(), DEFAULT_GITHUB_API);
    assert_eq!(config.git_host(), &GitHost::default());
    assert_eq!(config.git_host().as_str(), "github.com");
    assert_eq!(config.ca_file(), None);
    let empty = load_runner_config("github:\n").expect("loads");
    assert_eq!(empty, config);
}

#[test]
fn the_runner_github_block_takes_an_api_a_git_host_and_a_root() {
    let config = load_runner_config(
        "github:\n  api: http://127.0.0.1:9/api/\n  git: localhost:8443\n  ca_file: certs/root.pem\n",
    )
    .expect("loads");
    assert_eq!(config.github_api(), "http://127.0.0.1:9/api");
    assert_eq!(config.git_host().as_str(), "localhost:8443");
    assert_eq!(
        config.ca_file(),
        Some(std::path::Path::new("certs/root.pem"))
    );
    let config = load_runner_config("github: {git: Git.Example.test}\n").expect("loads");
    assert_eq!(config.git_host().as_str(), "git.example.test");
}

#[test]
fn the_runner_git_host_outside_the_grammar_is_refused_at_git() {
    for value in REFUSED_GIT {
        let text = format!("github:\n  git: {value:?}\n");
        let error = load_runner_config(&text).expect_err(value);
        assert_eq!(error.path(), "github.git", "{value}: {error}");
    }
    let error = load_runner_config("github: {git: 8443}\n").expect_err("not a string");
    assert_eq!(error.path(), "github.git", "{error}");
}

#[test]
fn the_runner_github_block_refuses_other_keys_and_bad_values() {
    for (text, path) in [
        ("github: {web: https://github.com}\n", "github.web"),
        ("github: {token: x}\n", "github.token"),
        ("github: 1\n", "github"),
        ("github: {api: api.github.com}\n", "github.api"),
        ("github: {api: 'ftp://x'}\n", "github.api"),
        ("github: {ca_file: ''}\n", "github.ca_file"),
        ("github: {ca_file: \"a\\nb\"}\n", "github.ca_file"),
        ("github: {ca_file: 3}\n", "github.ca_file"),
    ] {
        let error = load_runner_config(text).expect_err(text);
        assert_eq!(error.path(), path, "{text}: {error}");
    }
}

#[test]
fn both_harnesses_are_enabled_unless_the_mapping_says_otherwise() {
    for (text, expected) in [
        ("{}", &[Harness::Claude, Harness::Codex][..]),
        ("harnesses: {claude: }\n", &[Harness::Claude]),
        ("harnesses: {codex: {}}\n", &[Harness::Codex]),
        (
            "harnesses:\n  codex:\n  claude: {}\n",
            &[Harness::Claude, Harness::Codex],
        ),
        ("harnesses: {}\n", &[]),
    ] {
        let config = load_runner_config(text).expect(text);
        assert_eq!(config.harnesses(), expected, "{text}");
    }
    for (text, path) in [
        ("harnesses: {gemini: }\n", "harnesses.gemini"),
        ("harnesses: {Claude: }\n", "harnesses.Claude"),
        (
            "harnesses: {claude: {model: opus}}\n",
            "harnesses.claude.model",
        ),
        ("harnesses: {codex: true}\n", "harnesses.codex"),
        ("harnesses: [claude]\n", "harnesses"),
        ("harnesses:\n", "harnesses"),
    ] {
        let error = load_runner_config(text).expect_err(text);
        assert_eq!(error.path(), path, "{text}: {error}");
    }
}

#[test]
fn usage_poll_interval_bounds() {
    for value in ["59", "86401", "0", "-60", "true", "900.5", "'900'"] {
        let text = format!("usage_poll_interval: {value}\n");
        let error = load_runner_config(&text).expect_err("out of bounds");
        assert_eq!(error.path(), "usage_poll_interval", "{value}: {error}");
    }
    for seconds in [60, 900, 86_400] {
        let text = format!("usage_poll_interval: {seconds}\n");
        let config = load_runner_config(&text).expect("within bounds");
        assert_eq!(config.usage_poll_interval(), Duration::from_secs(seconds));
    }
    let config = load_runner_config("{}").expect("loads");
    assert_eq!(config.usage_poll_interval(), Duration::from_secs(900));
}
