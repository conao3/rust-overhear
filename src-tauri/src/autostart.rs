//! Login autostart (XDG autostart).
//!
//! The presence of `$XDG_CONFIG_HOME/autostart/overhear.desktop` is the single
//! source of truth, so toggling it from desktop settings stays consistent.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

/// Arguments marking a login autostart launch (starts without opening the studio window).
pub const AUTOSTART_ARGS: &str = "app start-app --autostart";

const FILE_NAME: &str = "overhear.desktop";

pub fn autostart_dir() -> Result<PathBuf> {
    std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|config| config.join("autostart"))
        .context("could not determine autostart directory")
}

/// Command written to the desktop entry `Exec=` field.
///
/// Packaged Nix builds pass `OVERHEAR_AUTOSTART_EXEC` so wrapper environment
/// variables (model and dictionary paths) are preserved.
pub fn exec_command() -> Result<String> {
    match std::env::var("OVERHEAR_AUTOSTART_EXEC") {
        Ok(exec) => Ok(exec),
        Err(_) => Ok(std::env::current_exe()
            .context("current_exe")?
            .display()
            .to_string()),
    }
}

pub fn is_enabled(dir: &Path) -> bool {
    dir.join(FILE_NAME).exists()
}

/// Quote a single argument according to the Desktop Entry Specification.
fn quote_exec_arg(arg: &str) -> Result<String> {
    if arg.chars().any(|c| c.is_control()) {
        return Err(anyhow!("autostart exec path contains control characters"));
    }
    let needs_quotes = arg.is_empty()
        || arg.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '"'
                    | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
                    | '%'
            )
        });
    if !needs_quotes {
        return Ok(arg.to_string());
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}

fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let tmp = path.with_extension("desktop.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .with_context(|| format!("failed to open {}", tmp.display()))?;
    file.write_all(content.as_bytes())
        .and_then(|_| file.sync_all())
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))
}

fn entry(exec: &str) -> Result<String> {
    let quoted = quote_exec_arg(exec)?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=overhear\n\
         Comment=Turn system audio into subtitles for language learning\n\
         Exec={quoted} {AUTOSTART_ARGS}\n\
         Icon=overhear\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    ))
}

pub fn enable(dir: &Path, exec: &str) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let path = dir.join(FILE_NAME);
    let content = entry(exec)?;
    atomic_write(&path, &content)
}

pub fn refresh(dir: &Path) -> Result<bool> {
    let path = dir.join(FILE_NAME);
    let current = match std::fs::read_to_string(&path) {
        Ok(current) => current,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut changed = false;
    let lines: Vec<String> = current
        .lines()
        .map(|line| {
            match line
                .strip_prefix("Exec=")
                .and_then(|exec| exec.strip_suffix(" --autostart"))
            {
                Some(exec) if !line.ends_with(AUTOSTART_ARGS) => {
                    changed = true;
                    format!("Exec={exec} {AUTOSTART_ARGS}")
                }
                _ => line.to_string(),
            }
        })
        .collect();
    if !changed {
        return Ok(false);
    }
    atomic_write(&path, &(lines.join("\n") + "\n"))?;
    Ok(true)
}

pub fn disable(dir: &Path) -> Result<()> {
    let path = dir.join(FILE_NAME);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_then_disable() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!is_enabled(dir.path()));

        enable(dir.path(), "overhear").unwrap();
        assert!(is_enabled(dir.path()));
        let entry = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(entry.contains("\nExec=overhear app start-app --autostart\n"));

        disable(dir.path()).unwrap();
        assert!(!is_enabled(dir.path()));
        disable(dir.path()).unwrap();
    }

    #[test]
    fn quotes_paths_with_spaces_and_special_chars() {
        let entry = entry("/opt/my apps/overhear$1").unwrap();
        assert!(entry.contains("\nExec=\"/opt/my apps/overhear\\$1\" app start-app --autostart\n"));
        let pct = super::entry("/opt/overhear%20bin").unwrap();
        assert!(pct.contains("\nExec=\"/opt/overhear%%20bin\" app start-app --autostart\n"));
        assert!(quote_exec_arg("/opt/bad\nline").is_err());
    }

    #[test]
    fn refresh_rewrites_the_flat_autostart_flag() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!refresh(dir.path()).unwrap());

        let path = dir.path().join(FILE_NAME);
        std::fs::write(
            &path,
            "[Desktop Entry]\nExec=/opt/overhear --autostart\nIcon=overhear\n",
        )
        .unwrap();
        assert!(refresh(dir.path()).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nExec=/opt/overhear app start-app --autostart\nIcon=overhear\n"
        );
        assert!(!refresh(dir.path()).unwrap());

        enable(dir.path(), "overhear").unwrap();
        assert!(!refresh(dir.path()).unwrap());
    }
}
