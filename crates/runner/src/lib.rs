//! The mintswarm runner: the daemon that drives coding-agent harnesses on its own machine.
//!
//! It holds the attempt supervisor and the worker pool that run each stage attempt as its own
//! harness process, `exec::attempt`, the git VCS adapter, `exec::git`, the process group a child leads and the order it is
//! ended in, `exec::process_group`, the runner's local state, `exec::store` (the
//! locked runner directory, the SQLite database, the blob store, the outbox and leases), the
//! machine's gate slots and the fair, bounded wait for one, `exec::gate_slots`, the
//! per-attempt tool directory that serves `msw-vcs` and `msw-tracker` to a stage, `exec::tools`,
//! the stage definitions rendered from the trusted store, `harness::render`, the poll of the
//! harness accounts' usage limits, `harness::usage`, and the ported dogfood tools behind
//! `mintswarm-runner tool <name>`: [`tool::save_output`], the port of
//! `save-output.py`, [`tool::msw_vcs`], the port of the `msw-vcs` shim, and [`tool::plan_floor`]
//! and [`tool::plan_decision`], the ports of `plan-approval/floor.py` and `decision.py`. It also
//! embeds the default activity rules, [`activity`], and the typosquat reference list,
//! [`popular_names`]. The runner directory, the directory the runner is started in, is joined,
//! opened and given a service file by [`runner_dir`]; `join` with a connection string registers
//! it with a plane through [`join`], over the TLS or loopback channel of [`plane_channel`]. The
//! access tokens a joined runner calls the plane with come from [`plane_auth`]. The gate
//! result cache's store, which `tool gate-select` reads and `tool run-gates`, the gate runner,
//! reads, records to and evicts, is [`gate_cache`]. The fact journal's one writer, which
//! `tool fact append`, `end`, `sweep`, `request`, `decision` and `root`, `tool field state set`
//! and `tool pr open` (and `tool ship` through it) write through, is [`journal`]; `tool fact
//! end`, `sweep`, `request` and `decision` and `tool metrics report` read the day files through
//! `mintswarm_proto::otlp::journal`. The runner's tracker corpus, its one
//! project's issues and pull requests indexed for search, is [`corpus`],
//! with its embedding facade [`corpus::embed`]. The runner's clone of the memory store, recall at
//! a revision and the save path are [`memory`]; a memory's layout, its reader and writer and the
//! output check that passes or refuses it before it is written are `mintswarm_rules::memory`. The daemon
//! `mintswarm-runner run` starts, with its session with the plane, is [`daemon`]. The capability
//! probe engine, which the daemon and `mintswarm-runner probe` run and whose results `Hello`
//! carries, is [`probe`].

/// The runner's execution side: git, its local store, the gate slots, the stage tools, the
/// process groups its children lead, and the attempt supervisor and worker pool.
pub mod exec {
    pub mod attempt;
    pub mod gate_slots;
    pub mod git;
    pub mod process_group;
    pub mod store;
    pub mod tools;
}

pub mod activity;

pub mod corpus;

pub mod daemon;

mod file_lock;

pub mod gate_cache;

pub mod harness;

pub mod join;

pub mod journal;

pub mod memory;

pub mod popular_names;

pub mod probe;

pub mod plane_auth;

pub mod plane_channel;

pub mod runner_dir;

/// The ported dogfood tools, each with the command line of the Python script it replaces.
pub mod tool;
