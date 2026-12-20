//! `orch man`: shows the embedded manual page through `man -l`, or prints it raw with `--print`.
//!
//! The roff source lives in `man/man1/orch.1` in the repository and is embedded in the binary so
//! the command works without an install step.

use std::io::Write as _;
use std::path::PathBuf;

const MAN_PAGE: &str = include_str!("../../man/man1/orch.1");

/// Runs `orch man [--print]`.
pub fn run(args: &[String]) -> Result<(), String> {
    let mut print = false;
    for arg in args {
        match arg.as_str() {
            "--print" => print = true,
            "--help" | "-h" => {
                print!(
                    "usage: orch man [--print]\n\nshows the manual page through `man -l`; `--print` prints the embedded roff text\n"
                );
                return Ok(());
            }
            other => return Err(format!("`man` does not take `{other}`\n\nuse `orch man` or `orch man --print`")),
        }
    }
    if print {
        print!("{MAN_PAGE}");
        std::io::stdout().flush().map_err(|error| format!("cannot print the manual page: {error}"))?;
        return Ok(());
    }
    let path = temp_page_path();
    std::fs::write(&path, MAN_PAGE)
        .map_err(|error| format!("cannot write the manual page to `{}`: {error}", path.display()))?;
    let result = std::process::Command::new("man").arg("-l").arg(&path).status();
    let _ = std::fs::remove_file(&path);
    match result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("`man` exited with status {status}; run `orch man --print` instead")),
        Err(error) => Err(format!("cannot run `man`: {error}; run `orch man --print` to print the manual page")),
    }
}

fn temp_page_path() -> PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("orch-man-{}-{unique}.1", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_manual_page_names_the_commands() {
        for command in ["orch init", "orch serve", ".B tui", "orch mcp", ".B man"] {
            assert!(MAN_PAGE.contains(command), "manual page mentions `{command}`");
        }
        assert!(MAN_PAGE.contains(".TH ORCH 1"), "manual page is roff man(1) source");
        assert!(MAN_PAGE.contains("workdir"), "manual page documents init flags");
        assert!(MAN_PAGE.contains("RUNTIME FILES"), "manual page documents runtime files");
    }
}
