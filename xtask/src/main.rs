//! The project's own checks, hosted on the plan tool.
//!
//! Every plan command — `status`, `task`, `state`, `plan`, `docs`, `next` — comes from the
//! `state-contract` crate; this binary only resolves the checkout the command runs in and will
//! grow the project's own checks beside them.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use state_contract::Config;

fn main() {
    let config = Config {
        runner: "cargo xtask".to_owned(),
        name: "xtask".to_owned(),
        project: "Orch".to_owned(),
        ..Config::default()
    };
    std::process::exit(state_contract::cli::run_main(&workspace_root(), &[], config));
}

/// The checkout the command runs in: nearest ancestor holding a plan and a manifest, so a worktree
/// reads its own plan and never the one the binary was built in.
fn workspace_root() -> PathBuf {
    let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    root_of(&start).unwrap_or(start)
}

fn root_of(from: &Path) -> Option<PathBuf> {
    from.ancestors()
        .find(|candidate| candidate.join("plan/STATUS.md").is_file() && candidate.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}
