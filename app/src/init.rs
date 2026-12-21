//! `orch init`: builds a local `orch.json` from git worktrees or explicit workdirs.
//!
//! This is a one-time setup helper only: it reads `git worktree list --porcelain` or the
//! `--workdir` flags, asks for the provider/model when they were not passed as flags, and writes the
//! stream rows with the shared [`DEFAULT_CONFIG`](crate::DEFAULT_CONFIG). The supervisor, console
//! and backends never call git or read any project file (ADR 0005).

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use orch_core::{ModelChoice, StreamKey};
use orch_supervisor::{StreamSpec, WorkspaceConfig};

const INIT_USAGE: &str = "\
usage: orch init [options]

Writes orch.json in the current directory (or --config <path>):
  default         ask git worktree list --porcelain for every worktree and branch
  --workdir <key>=<path>   add one stream by hand and skip git entirely (repeatable;
                           without `key=`, the key comes from the directory name)
  --backend <name>         backend for every stream (default: pi)
  --provider <name>        provider for every stream (omit for none; prompted if no --model)
  --model <name>           model for every stream (prompted with the provider if absent)
  --config <path>          config path to write (default: orch.json)
  --no-chief               do not add the chief stream in .orch/chief
  --force                  overwrite an existing config
";

/// Runs `orch init` with its command-line arguments (without the leading `init`).
pub fn run(args: &[String]) -> Result<(), String> {
    let options = parse_options(args)?;
    if options.help {
        print!("{INIT_USAGE}");
        return Ok(());
    }
    let config_path = options.config.unwrap_or_else(|| PathBuf::from(crate::DEFAULT_CONFIG));
    if config_path.exists() && !options.force {
        return Err(format!("`{}` already exists; pass `--force` to overwrite it", config_path.display()));
    }
    let mut provider = options.provider;
    let mut model = options.model;
    if model.is_none() {
        if !options.provider_given {
            let answer = prompt("Provider (blank for none): ")?;
            provider = if answer.is_empty() { None } else { Some(answer) };
        }
        let answer = prompt_model()?;
        model = Some(answer);
    }
    let model = model.ok_or_else(|| "`orch init` needs a model name".to_owned())?;
    if model.is_empty() {
        return Err("`orch init` needs a non-empty model name".to_owned());
    }
    let model = ModelChoice { provider, model };

    let mut streams = if options.workdirs.is_empty() {
        let worktrees = git_worktrees()?;
        streams_from_worktrees(worktrees, &options.backend, &model)?
    } else {
        let worktrees = explicit_worktrees(&options.workdirs)?;
        streams_from_worktrees(worktrees, &options.backend, &model)?
    };
    let chief = if options.no_chief {
        None
    } else {
        let mut used: HashSet<String> = streams.iter().map(|spec| spec.key.as_str().to_owned()).collect();
        let chief_key = StreamKey::new(&unique_key("chief", &mut used)).map_err(|error| error.0)?;
        let base =
            config_path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let chief_dir = base.join(".orch").join("chief");
        std::fs::create_dir_all(&chief_dir)
            .map_err(|error| format!("cannot create the chief workdir `{}`: {error}", chief_dir.display()))?;
        let chief_dir = std::fs::canonicalize(&chief_dir).unwrap_or(chief_dir);
        streams.push(
            StreamSpec::new(chief_key.clone(), chief_dir, &options.backend, model.clone()).with_label("chief agent"),
        );
        Some(chief_key)
    };
    let workspace = WorkspaceConfig {
        streams,
        chief,
        chief_instructions: None,
        chief_permission_policy: orch_supervisor::ChiefPermissionPolicy::Ask,
        chief_permission_rules: Vec::new(),
        chief_permissions: orch_supervisor::PermissionRules::default(),
        idle_sleep_seconds: None,
    };
    workspace.save(&config_path).map_err(|error| error.0)?;
    println!("wrote {} stream(s) to {}", workspace.streams.len(), config_path.display());
    for spec in &workspace.streams {
        println!("  {} -> {}", spec.key, spec.workdir.display());
    }
    println!("next: run `orch serve --config {}` and then `orch tui`", config_path.display());
    Ok(())
}

struct InitOptions {
    config: Option<PathBuf>,
    force: bool,
    backend: String,
    provider: Option<String>,
    provider_given: bool,
    model: Option<String>,
    workdirs: Vec<String>,
    no_chief: bool,
    help: bool,
}

fn parse_options(args: &[String]) -> Result<InitOptions, String> {
    let mut options = InitOptions {
        config: None,
        force: false,
        backend: "pi".to_owned(),
        provider: None,
        provider_given: false,
        model: None,
        workdirs: Vec::new(),
        no_chief: false,
        help: false,
    };
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--help" | "-h") => {
                options.help = true;
                index += 1;
            }
            Some("--force") => {
                options.force = true;
                index += 1;
            }
            Some("--no-chief") => {
                options.no_chief = true;
                index += 1;
            }
            Some("--config") => {
                let value = args.get(index + 1).ok_or("`--config` needs a path")?;
                options.config = Some(PathBuf::from(value));
                index += 2;
            }
            Some("--backend") => {
                let value = args.get(index + 1).ok_or("`--backend` needs a name")?;
                if value.trim().is_empty() {
                    return Err("`--backend` needs a non-empty name".to_owned());
                }
                options.backend = value.trim().to_owned();
                index += 2;
            }
            Some("--provider") => {
                let value = args.get(index + 1).ok_or("`--provider` needs a name or an empty string")?;
                options.provider_given = true;
                options.provider = if value.trim().is_empty() { None } else { Some(value.trim().to_owned()) };
                index += 2;
            }
            Some("--model") => {
                let value = args.get(index + 1).ok_or("`--model` needs a name")?;
                if value.trim().is_empty() {
                    return Err("`--model` needs a non-empty name".to_owned());
                }
                options.model = Some(value.trim().to_owned());
                index += 2;
            }
            Some("--workdir") => {
                let value = args.get(index + 1).ok_or("`--workdir` needs `<key>=<path>` or a path")?;
                if value.trim().is_empty() {
                    return Err("`--workdir` needs `<key>=<path>` or a path".to_owned());
                }
                options.workdirs.push(value.trim().to_owned());
                index += 2;
            }
            Some(other) => return Err(format!("`init` does not take `{other}`\n\n{INIT_USAGE}")),
            None => break,
        }
    }
    Ok(options)
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    let mut stdout = std::io::stdout();
    stdout.flush().map_err(|error| format!("cannot write the prompt: {error}"))?;
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line).map_err(|error| format!("cannot read the answer: {error}"))?;
    if read == 0 {
        return Err("stdin closed before provider/model were given; pass `--provider` and `--model`".to_owned());
    }
    Ok(line.trim().to_owned())
}

fn prompt_model() -> Result<String, String> {
    loop {
        let answer = prompt("Model: ")?;
        if !answer.is_empty() {
            return Ok(answer);
        }
        eprintln!("orch: a model name is required");
    }
}

/// One worktree candidate before it becomes a stream row.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Worktree {
    path: PathBuf,
    branch: Option<String>,
}

/// Parses `git worktree list --porcelain` into worktree candidates, skipping bare entries.
fn parse_worktree_porcelain(text: &str) -> Result<Vec<Worktree>, String> {
    let mut worktrees = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut bare = false;
    let mut detached = false;
    let flush = |worktrees: &mut Vec<Worktree>,
                 path: &mut Option<PathBuf>,
                 branch: &mut Option<String>,
                 bare: &mut bool,
                 detached: &mut bool| {
        if let Some(current) = path.take()
            && !*bare
        {
            let branch = if *detached { None } else { branch.take() };
            worktrees.push(Worktree { path: current, branch });
        }
        *branch = None;
        *bare = false;
        *detached = false;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut worktrees, &mut path, &mut branch, &mut bare, &mut detached);
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            flush(&mut worktrees, &mut path, &mut branch, &mut bare, &mut detached);
            if rest.trim().is_empty() {
                return Err("git worktree list returned an empty worktree path".to_owned());
            }
            path = Some(PathBuf::from(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            let reference = rest.trim();
            let short = reference.strip_prefix("refs/heads/").unwrap_or(reference);
            if !short.is_empty() {
                branch = Some(short.to_owned());
            }
        } else if line == "bare" {
            bare = true;
        } else if line == "detached" {
            detached = true;
        }
    }
    flush(&mut worktrees, &mut path, &mut branch, &mut bare, &mut detached);
    if worktrees.is_empty() {
        return Err("git worktree list returned no worktrees".to_owned());
    }
    Ok(worktrees)
}

fn git_worktrees() -> Result<Vec<Worktree>, String> {
    let output = Command::new("git").args(["worktree", "list", "--porcelain"]).output().map_err(|error| {
        format!("cannot run `git worktree list --porcelain`: {error}; pass `--workdir <key>=<path>` to skip git")
    })?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let reason = if reason.is_empty() { "no reason given".to_owned() } else { reason };
        return Err(format!(
            "`git worktree list --porcelain` failed: {reason}; pass `--workdir <key>=<path>` to skip git"
        ));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|error| format!("`git worktree list` returned non-UTF-8 output: {error}"))?;
    parse_worktree_porcelain(&text)
}

fn explicit_worktrees(values: &[String]) -> Result<Vec<Worktree>, String> {
    let mut worktrees = Vec::new();
    for value in values {
        let (branch, path_text) = match value.split_once('=') {
            Some((key, path)) => {
                let key = key.trim();
                if key.is_empty() {
                    return Err(format!("`--workdir {value}` has an empty stream key before `=`"));
                }
                (Some(key.to_owned()), path.trim())
            }
            None => (None, value.trim()),
        };
        if path_text.is_empty() {
            return Err(format!("`--workdir {value}` has an empty path"));
        }
        let path = PathBuf::from(path_text);
        if !path.is_dir() {
            return Err(format!("workdir `{}` is not an existing directory", path.display()));
        }
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        worktrees.push(Worktree { path, branch });
    }
    Ok(worktrees)
}

fn streams_from_worktrees(
    worktrees: Vec<Worktree>,
    backend: &str,
    model: &ModelChoice,
) -> Result<Vec<StreamSpec>, String> {
    let mut streams = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for worktree in worktrees {
        if !worktree.path.is_dir() {
            eprintln!("orch: skipping `{}`: its directory does not exist", worktree.path.display());
            continue;
        }
        let path = std::fs::canonicalize(&worktree.path).unwrap_or(worktree.path);
        let fallback = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("stream")
            .to_owned();
        let (raw_key, label) = match worktree.branch {
            Some(branch) => (branch.clone(), branch),
            None => (fallback.clone(), fallback),
        };
        let base = sanitize_key(&raw_key);
        let key_text = unique_key(&base, &mut used);
        let key =
            StreamKey::new(&key_text).map_err(|error| format!("cannot use `{raw_key}` as a stream key: {error}"))?;
        streams.push(StreamSpec::new(key, path, backend, model.clone()).with_label(label));
    }
    if streams.is_empty() {
        return Err("`orch init` found no existing worktrees to write".to_owned());
    }
    Ok(streams)
}

fn sanitize_key(raw: &str) -> String {
    let mut key = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            key.push(lower);
            last_dash = false;
        } else if !key.is_empty() && !last_dash {
            key.push('-');
            last_dash = true;
        }
    }
    while key.ends_with('-') {
        key.pop();
    }
    if key.is_empty() {
        key.push_str("stream");
    }
    if !key.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        key.insert_str(0, "s-");
    }
    if key.len() > 64 {
        key.truncate(64);
        while key.ends_with('-') {
            key.pop();
        }
    }
    key
}

fn unique_key(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_owned()) {
        return base.to_owned();
    }
    let mut suffix: u64 = 2;
    loop {
        let candidate = format!("{base}-{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
        if suffix == u64::MAX {
            return candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_sanitized_and_unique() -> Result<(), String> {
        assert_eq!(sanitize_key("dev"), "dev");
        assert_eq!(sanitize_key("feature/Login Flow"), "feature-login-flow");
        assert_eq!(sanitize_key("123"), "s-123");
        assert_eq!(sanitize_key("--"), "stream");
        let mut used = HashSet::new();
        assert_eq!(unique_key("dev", &mut used), "dev");
        assert_eq!(unique_key("dev", &mut used), "dev-2");
        assert_eq!(unique_key("dev", &mut used), "dev-3");
        Ok(())
    }

    #[test]
    fn porcelain_parser_keeps_branches_and_skips_bare_worktrees() -> Result<(), String> {
        let text = "\
worktree /tmp/main
HEAD 1111111111111111111111111111111111111111
branch refs/heads/dev

worktree /tmp/linked
HEAD 2222222222222222222222222222222222222222
branch refs/heads/feature/one

worktree /tmp/detached
HEAD 3333333333333333333333333333333333333333
detached

worktree /tmp/bare.git
bare
";
        let worktrees = parse_worktree_porcelain(text)?;
        assert_eq!(
            worktrees,
            vec![
                Worktree { path: PathBuf::from("/tmp/main"), branch: Some("dev".to_owned()) },
                Worktree { path: PathBuf::from("/tmp/linked"), branch: Some("feature/one".to_owned()) },
                Worktree { path: PathBuf::from("/tmp/detached"), branch: None },
            ]
        );
        Ok(())
    }

    #[test]
    fn explicit_workdir_accepts_key_path_and_missing_path_is_named() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("orch-init-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let value = format!("dev={}", dir.display());
        let worktrees = explicit_worktrees(&[value])?;
        let first = worktrees.first().ok_or("missing worktree")?;
        assert_eq!(first.branch.as_deref(), Some("dev"));
        assert_eq!(first.path, std::fs::canonicalize(&dir).map_err(|error| error.to_string())?);
        let error = explicit_worktrees(&["dev=/no/such/orch-dir".to_owned()]).err().unwrap_or_default();
        assert!(error.contains("/no/such/orch-dir"), "the missing path is named: {error}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
