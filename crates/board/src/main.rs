//! `mintswarm-board`: serves the read-only departures board of `BOARD_REPO` on `BOARD_LISTEN`
//! until ctrl-c or SIGTERM. It takes no arguments and reads its configuration from the
//! environment only; a configuration error exits 2 naming the variable, never its value. Log
//! lines go to stderr, from INFO up, one per event.

use std::fmt;
use std::process::ExitCode;

use mintswarm_board::config::Config;
use mintswarm_github::{Clock, GITHUB_API};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!("mintswarm-board: takes no arguments; it is configured by BOARD_* variables");
        return ExitCode::from(2);
    }
    let config = match Config::from_vars(std::env::vars_os()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("mintswarm-board: {error}");
            return ExitCode::from(2);
        }
    };
    if tracing::subscriber::set_global_default(Stderr).is_err() {
        eprintln!("mintswarm-board: cannot install the log subscriber");
        return ExitCode::FAILURE;
    }
    let listener = match tokio::net::TcpListener::bind(config.listen).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!(
                "mintswarm-board: cannot listen on {}: {error}",
                config.listen
            );
            return ExitCode::FAILURE;
        }
    };
    let listen = config.listen;
    let running = match mintswarm_board::start(config, GITHUB_API, Clock::system()) {
        Ok(running) => running,
        Err(error) => {
            eprintln!("mintswarm-board: {error}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(%listen, "serving the board");
    match axum::serve(listener, running.router)
        .with_graceful_shutdown(shutdown())
        .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mintswarm-board: serving failed: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Resolves on ctrl-c or SIGTERM.
async fn shutdown() {
    let interrupt = tokio::signal::ctrl_c();
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = interrupt => {}
                _ = terminate.recv() => {}
            }
        }
        Err(_) => {
            let _ = interrupt.await;
        }
    }
}

/// A `tracing` subscriber writing each event from INFO up to stderr as one line: its level,
/// target, message and fields. Spans are not recorded.
struct Stderr;

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.0.push_str(&format!(" {value:?}"));
        } else {
            self.0.push_str(&format!(" {}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(&format!(" {value}"));
        } else {
            self.0.push_str(&format!(" {}={value}", field.name()));
        }
    }
}

impl Subscriber for Stderr {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::INFO
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::INFO)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        let mut line = Line(format!("{} {}:", metadata.level(), metadata.target()));
        event.record(&mut line);
        eprintln!("{}", line.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}
