//! `yuzuki agent install | uninstall | status`: puts the YUZUKI Skill where
//! the user's own agent (BYOA) reads skills, so the agent drives YUZUKI
//! through this CLI. No MCP server is registered: a CLI call is cheaper for
//! the agent than an MCP round trip and needs no host configuration.
//!
//! The Skill files are compiled into this binary, so installing needs no repo
//! checkout and always matches the CLI that carries it. The installed
//! SKILL.md also names this binary's absolute path, so the agent can run it
//! even when `yuzuki` is not on PATH. Nothing here talks to the Desktop.
//!
//! Skill folders (Agent Skills standard; user scope, or --project):
//! - agents: ~/.agents/skills, read by Codex, Cursor, Gemini CLI, GitHub
//!   Copilot and others (project: .agents/skills)
//! - claude-code: ~/.claude/skills (project: .claude/skills); Claude Code
//!   does not read .agents/skills

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use yuzuki_client::ClientError;

/// The Skill as shipped: (path inside the skill folder, contents).
pub const SKILL_FILES: &[(&str, &str)] = &[
    (
        "SKILL.md",
        include_str!("../../../.agents/skills/yuzuki/SKILL.md"),
    ),
    (
        "references/commands.md",
        include_str!("../../../.agents/skills/yuzuki/references/commands.md"),
    ),
    (
        "references/developer-workers.md",
        include_str!("../../../.agents/skills/yuzuki/references/developer-workers.md"),
    ),
];

const SKILL_NAME: &str = "yuzuki";

/// Host names accepted by --host, and the skill folder each one uses.
const HOST_ALIASES: &[(&str, &str)] = &[
    ("agents", "agents"),
    ("codex", "agents"),
    ("cursor", "agents"),
    ("gemini", "agents"),
    ("copilot", "agents"),
    ("claude-code", "claude-code"),
    ("claude", "claude-code"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
    Status,
}

pub struct Options {
    pub action: Action,
    /// Hosts asked for; empty means the shared .agents folder plus Claude
    /// Code when it is installed.
    pub hosts: Vec<String>,
    /// Install into a project instead of the user's home.
    pub project: Option<PathBuf>,
    pub dry_run: bool,
    /// Home directory override (tests); default HOME / USERPROFILE.
    pub home: Option<PathBuf>,
    /// The CLI path written into the installed Skill; default this binary.
    pub cli_path: Option<PathBuf>,
}

struct Target {
    id: &'static str,
    readers: &'static str,
    skill_dir: PathBuf,
    /// Selected when no --host is given.
    default: bool,
}

fn targets(home: &Path, project: Option<&Path>) -> Vec<Target> {
    let base = project.unwrap_or(home);
    vec![
        Target {
            id: "agents",
            readers: "Codex, Cursor, Gemini CLI, GitHub Copilot",
            skill_dir: base.join(".agents/skills").join(SKILL_NAME),
            default: true,
        },
        Target {
            id: "claude-code",
            readers: "Claude Code",
            skill_dir: base.join(".claude/skills").join(SKILL_NAME),
            default: home.join(".claude").exists() || base.join(".claude").exists(),
        },
    ]
}

fn home_dir(opts: &Options) -> Result<PathBuf, ClientError> {
    opts.home
        .clone()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .ok_or_else(|| ClientError::new("not_found", "cannot find the home directory"))
}

/// SKILL.md as installed: the shipped text plus where this CLI lives.
pub fn rendered_files(cli: Option<&Path>) -> Vec<(&'static str, String)> {
    SKILL_FILES
        .iter()
        .map(|(rel, text)| {
            let text = match (*rel, cli) {
                ("SKILL.md", Some(cli)) => with_cli_path(text, cli),
                _ => text.to_string(),
            };
            (*rel, text)
        })
        .collect()
}

fn with_cli_path(skill: &str, cli: &Path) -> String {
    // After the front matter's closing '---' line.
    let Some(end) = skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.find("\n---\n"))
        .map(|at| at + "---\n".len() + "\n---\n".len())
    else {
        return skill.to_string();
    };
    format!(
        "{}\n> Installed by `yuzuki agent install`. The CLI on this machine is `{}`: if `yuzuki` is not on PATH, run that path instead of `yuzuki` in every command below.\n{}",
        &skill[..end],
        cli.display(),
        &skill[end..]
    )
}

pub fn run(opts: &Options) -> Result<Value, ClientError> {
    let home = home_dir(opts)?;
    let project = match &opts.project {
        Some(dir) => {
            let dir = std::path::absolute(dir).map_err(|e| {
                ClientError::new(
                    "invalid_input",
                    format!("cannot resolve {}: {e}", dir.display()),
                )
            })?;
            if !dir.is_dir() {
                return Err(ClientError::new(
                    "not_found",
                    format!("project folder does not exist: {}", dir.display()),
                ));
            }
            Some(dir)
        }
        None => None,
    };
    let mut wanted = Vec::new();
    for host in &opts.hosts {
        if host == "all" {
            wanted.extend(["agents", "claude-code"]);
            continue;
        }
        let Some((_, id)) = HOST_ALIASES.iter().find(|(name, _)| name == host) else {
            let names: Vec<&str> = HOST_ALIASES.iter().map(|(name, _)| *name).collect();
            return Err(ClientError::new(
                "usage",
                format!(
                    "unknown host {host}; expected one of {} or all",
                    names.join(", ")
                ),
            ));
        };
        wanted.push(id);
    }
    // In a project the CLI path is machine-specific, so the checked-in copy
    // stays as shipped.
    let cli = match (&project, &opts.cli_path) {
        (Some(_), _) => None,
        (None, Some(path)) => Some(path.clone()),
        (None, None) => std::env::current_exe().ok(),
    };
    let files = rendered_files(cli.as_deref());

    let mut reports = Vec::new();
    for target in targets(&home, project.as_deref()) {
        let selected = if wanted.is_empty() {
            target.default
        } else {
            wanted.contains(&target.id)
        };
        if !selected && opts.action != Action::Status {
            continue;
        }
        let mut report = Map::new();
        report.insert("target".into(), json!(target.id));
        report.insert("read_by".into(), json!(target.readers));
        report.insert("path".into(), json!(target.skill_dir.display().to_string()));
        let state = skill_state(&target.skill_dir, &files);
        match opts.action {
            Action::Status => {
                report.insert("state".into(), json!(state));
            }
            Action::Install => {
                let result = match state {
                    "current" => "unchanged",
                    "absent" => "installed",
                    _ => "updated",
                };
                if result != "unchanged" && !opts.dry_run {
                    for (rel, text) in &files {
                        write_atomic(&target.skill_dir.join(rel), text.as_bytes())?;
                    }
                }
                report.insert("result".into(), json!(result));
            }
            Action::Uninstall => {
                let result = if state == "absent" {
                    "absent"
                } else if !is_ours(&target.skill_dir) {
                    "kept: SKILL.md there is not the yuzuki skill"
                } else {
                    if !opts.dry_run {
                        std::fs::remove_dir_all(&target.skill_dir)
                            .map_err(|e| io_error(&target.skill_dir, e))?;
                    }
                    "removed"
                };
                report.insert("result".into(), json!(result));
            }
        }
        reports.push(Value::Object(report));
    }

    let mut next = Vec::new();
    if opts.action == Action::Install {
        next.push(
            "Restart your agent (or start a new session) so it picks up the yuzuki skill."
                .to_string(),
        );
        next.push(
            "Then ask it, for example: \"Dub ~/asmr/track01.wav into Chinese with YUZUKI\"."
                .to_string(),
        );
        if project.is_none() && !on_path() {
            next.push(
                "yuzuki is not on PATH; the skill names its full path, so agents can still run it."
                    .to_string(),
            );
        }
    }
    Ok(json!({
        "action": match opts.action {
            Action::Install => "install",
            Action::Uninstall => "uninstall",
            Action::Status => "status",
        },
        "dry_run": opts.dry_run,
        "scope": if project.is_some() { "project" } else { "user" },
        "cli": cli.map(|path| path.display().to_string()),
        "targets": reports,
        "next_steps": next,
    }))
}

fn skill_state(dir: &Path, files: &[(&str, String)]) -> &'static str {
    if !dir.join("SKILL.md").is_file() {
        return "absent";
    }
    let current = files
        .iter()
        .all(|(rel, text)| std::fs::read_to_string(dir.join(rel)).is_ok_and(|have| have == *text));
    if current {
        "current"
    } else {
        "outdated"
    }
}

/// Only remove a folder that is ours: its SKILL.md is named yuzuki.
fn is_ours(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("SKILL.md"))
        .is_ok_and(|text| text.lines().any(|line| line.trim() == "name: yuzuki"))
}

fn on_path() -> bool {
    let name = format!("yuzuki{}", std::env::consts::EXE_SUFFIX);
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(&name).is_file()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".yuzuki-tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes).map_err(|e| io_error(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_error(path, e)
    })
}

fn io_error(path: &Path, error: std::io::Error) -> ClientError {
    ClientError::new("io", format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yuzuki-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn opts(home: &Path, action: Action, hosts: &[&str]) -> Options {
        Options {
            action,
            hosts: hosts.iter().map(|h| h.to_string()).collect(),
            project: None,
            dry_run: false,
            home: Some(home.to_path_buf()),
            cli_path: Some(PathBuf::from("/opt/yuzuki/yuzuki")),
        }
    }

    #[test]
    fn shipped_skill_has_front_matter() {
        let skill = SKILL_FILES[0].1;
        assert!(skill.starts_with("---\nname: yuzuki\n"));
        assert!(skill.contains("\ndescription: "));
    }

    #[test]
    fn installed_skill_names_the_cli_after_the_front_matter() {
        let text = with_cli_path(SKILL_FILES[0].1, Path::new("/opt/yuzuki/yuzuki"));
        let (front, body) = text.split_once("\n---\n").unwrap();
        assert!(front.starts_with("---\nname: yuzuki"));
        assert!(body
            .trim_start()
            .starts_with("> Installed by `yuzuki agent install`"));
        assert!(body.contains("`/opt/yuzuki/yuzuki`"));
    }

    #[test]
    fn install_is_idempotent_and_uninstall_removes_only_ours() {
        let home = temp("install");
        // Without --host: the shared folder always, Claude Code only when present.
        let first = run(&opts(&home, Action::Install, &[])).unwrap();
        assert_eq!(first["targets"].as_array().unwrap().len(), 1, "{first}");
        assert_eq!(first["targets"][0]["result"], "installed");
        assert!(home
            .join(".agents/skills/yuzuki/references/commands.md")
            .is_file());

        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let second = run(&opts(&home, Action::Install, &[])).unwrap();
        let results: Vec<&str> = second["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["result"].as_str().unwrap())
            .collect();
        assert_eq!(results, ["unchanged", "installed"]);

        let status = run(&opts(&home, Action::Status, &[])).unwrap();
        assert_eq!(status["targets"][0]["state"], "current");

        // A different CLI path makes the installed copy outdated.
        let mut moved = opts(&home, Action::Install, &["codex"]);
        moved.cli_path = Some(PathBuf::from("/usr/local/bin/yuzuki"));
        let updated = run(&moved).unwrap();
        assert_eq!(updated["targets"][0]["result"], "updated");

        // Someone else's skill with our folder name is left alone.
        std::fs::write(
            home.join(".claude/skills/yuzuki/SKILL.md"),
            "---\nname: other\n---\n",
        )
        .unwrap();
        let removed = run(&opts(&home, Action::Uninstall, &["all"])).unwrap();
        assert_eq!(removed["targets"][0]["result"], "removed");
        assert!(removed["targets"][1]["result"]
            .as_str()
            .unwrap()
            .starts_with("kept"));
        assert!(!home.join(".agents/skills/yuzuki").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn project_scope_keeps_the_shipped_text_and_dry_run_writes_nothing() {
        let home = temp("project-home");
        let project = temp("project");
        let mut o = opts(&home, Action::Install, &["all"]);
        o.project = Some(project.clone());
        o.dry_run = true;
        let planned = run(&o).unwrap();
        assert_eq!(planned["targets"][0]["result"], "installed");
        assert!(!project.join(".agents").exists());
        o.dry_run = false;
        run(&o).unwrap();
        let installed =
            std::fs::read_to_string(project.join(".claude/skills/yuzuki/SKILL.md")).unwrap();
        assert_eq!(installed, SKILL_FILES[0].1);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn unknown_host_is_a_usage_error() {
        let home = temp("unknown");
        let error = run(&opts(&home, Action::Install, &["emacs"])).unwrap_err();
        assert_eq!(error.code, "usage");
        let _ = std::fs::remove_dir_all(&home);
    }
}
