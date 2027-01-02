//! `scripts/repair-harness` (#131), run against a fake Homebrew Caskroom.
//! Nothing here touches an installed harness: the harness is a shell script
//! in a temporary directory, found through a `PATH` this test sets.
//!
//! The fake's "stall" is an extended attribute on it: it hangs while the
//! attribute is there, and the script's fresh copy (`cp -X`) does not carry
//! it -- the same shape as the incident, where the same bytes in a fresh
//! folder started at once. A companion beside it, `codex-code-mode-host`,
//! stalls the same way: the harness answering `--version` is not enough.
//! The signature is a stub `codesign` on `PATH`, so
//! the script's own decisions -- refuse on a bad signature, refuse on the
//! wrong team -- are what is tested; one case uses the real `codesign` to
//! show an unsigned folder is refused by the real thing too.
#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const STUCK_ATTR: &str = "com.factory.test.stuck";

/// The script's patience in these tests, in seconds. The copy it makes is a
/// new executable, and macOS checks those on their first exec, in one queue
/// for the whole host: more than 5 s on a busy one.
const PATIENCE: &str = "20";

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/repair-harness")
}

fn write_exe(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A harness, or its companion, that has already run once, so that first exec
/// is not what the script waits for: only a stall is.
fn write_program(path: &Path, body: &str) {
    write_exe(path, &format!("#!/bin/sh\n[ -n \"$FACTORY_FAKE_WARMUP\" ] && exit 0\n{body}"));
    let warm = Command::new(path).env("FACTORY_FAKE_WARMUP", "1").status().unwrap();
    assert!(warm.success(), "the fake runs at all");
}

struct Fixture {
    dir: PathBuf,
    /// `<dir>/Caskroom/<cask>/<version>`
    folder: PathBuf,
    /// Where the program is found on PATH: a symlink into the folder.
    bin_dir: PathBuf,
    /// The stub `codesign`, first on PATH when used.
    stub_dir: PathBuf,
}

impl Fixture {
    /// codex, with the companion it starts from beside itself.
    fn new(name: &str) -> Self {
        let f = Self::cask(name, "codex", "0.157.0", "bin/codex");
        // The companion stalls the same way, and answers `--help` rather than
        // `--version`.
        write_program(
            &f.folder.join("bin/codex-code-mode-host"),
            &format!(
                "if xattr -p {STUCK_ATTR} \"$0\" >/dev/null 2>&1; then exec sleep 600; fi\n[ \"$1\" = --help ] || exit 2\necho 'Usage: codex-code-mode-host [OPTIONS]'\n"
            ),
        );
        std::fs::write(f.folder.join("codex-package.json"), "{}").unwrap();
        f
    }

    /// One Homebrew cask, its program at `inside` the version folder and
    /// linked on PATH under its own file name.
    fn cask(name: &str, cask: &str, version: &str, inside: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("factory-repair-{name}-{}", uuid::Uuid::new_v4()));
        let folder = dir.join("Caskroom").join(cask).join(version);
        let binary = folder.join(inside);
        let program = binary.file_name().unwrap().to_str().unwrap().to_string();
        write_program(
            &binary,
            &format!(
                "if xattr -p {STUCK_ATTR} \"$0\" >/dev/null 2>&1; then exec sleep 600; fi\necho '{program} {version}'\n"
            ),
        );
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::os::unix::fs::symlink(&binary, bin_dir.join(&program)).unwrap();
        let stub_dir = dir.join("stub");
        write_exe(
            &stub_dir.join("codesign"),
            "#!/bin/sh\n\
             case \"$1\" in\n\
               --verify) exit \"${FAKE_SIGN_STATUS:-0}\" ;;\n\
               -dv) echo \"Identifier=fake\" >&2; echo \"TeamIdentifier=${FAKE_TEAM:-2DC432GLL2}\" >&2; exit 0 ;;\n\
             esac\n\
             exit 1\n",
        );
        Self { dir, folder, bin_dir, stub_dir }
    }

    fn stick(&self) {
        self.stick_one("bin/codex");
    }

    fn stick_one(&self, inside: &str) {
        let status = Command::new("xattr")
            .args(["-w", STUCK_ATTR, "1"])
            .arg(self.folder.join(inside))
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn run(&self, args: &[&str], stub: bool, env: &[(&str, &str)]) -> Output {
        let mut path = String::new();
        if stub {
            path.push_str(&format!("{}:", self.stub_dir.display()));
        }
        path.push_str(&format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.bin_dir.display()));
        let mut cmd = Command::new("/bin/bash");
        cmd.arg(script())
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.dir)
            .env("TMPDIR", &self.dir)
            .env("REPAIR_HARNESS_TIMEOUT", PATIENCE);
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    /// Every name in the cask's folder, sorted.
    fn versions(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.folder.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn a_stuck_install_is_swapped_for_a_fresh_copy_and_the_old_one_is_kept() {
    let f = Fixture::new("swap");
    f.stick();
    let out = f.run(&["codex"], true, &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("repaired"), "{}", text(&out));

    let versions = f.versions();
    assert_eq!(versions, vec!["0.157.0", "0.157.0.stuck"], "{versions:?}");
    // The one in place answers; the kept one still carries the stall and
    // everything it had -- nothing was deleted.
    let fresh = Command::new(f.bin_dir.join("codex")).arg("--version").output().unwrap();
    assert!(fresh.status.success());
    let kept = f.folder.with_file_name("0.157.0.stuck");
    assert!(kept.join("codex-package.json").exists());
    let attr = Command::new("xattr").args(["-p", STUCK_ATTR]).arg(kept.join("bin/codex")).output().unwrap();
    assert!(attr.status.success(), "the old folder is kept exactly as it was");
}

#[test]
fn a_stuck_companion_is_repaired_though_the_harness_answers_its_version() {
    let f = Fixture::new("companion");
    f.stick_one("bin/codex-code-mode-host");
    let out = f.run(&["codex"], true, &[]);
    assert!(out.status.success(), "{}", text(&out));
    let said = text(&out);
    assert!(said.contains("codex-code-mode-host --help: did not answer"), "{said}");
    assert!(said.contains("repaired"), "{said}");
    assert_eq!(f.versions(), vec!["0.157.0", "0.157.0.stuck"]);
    let host = Command::new(f.folder.join("bin/codex-code-mode-host")).arg("--help").output().unwrap();
    assert!(host.status.success(), "the companion in place starts");
}

#[test]
fn a_companion_from_another_team_is_refused_and_nothing_changes() {
    let f = Fixture::new("companion-team");
    f.stick_one("bin/codex-code-mode-host");
    // The stub answers by path: the companion alone names another team.
    write_exe(
        &f.stub_dir.join("codesign"),
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --verify) exit 0 ;;\n\
           -dv) case \"$3\" in *code-mode-host) t=ABCDE12345 ;; *) t=2DC432GLL2 ;; esac\n\
                echo \"TeamIdentifier=$t\" >&2; exit 0 ;;\n\
         esac\n\
         exit 1\n",
    );
    let out = f.run(&["codex"], true, &[]);
    assert!(!out.status.success());
    let said = text(&out);
    assert!(said.contains("refusing") && said.contains("codex-code-mode-host") && said.contains("ABCDE12345"), "{said}");
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn a_second_repair_keeps_the_first_stuck_folder_too() {
    let f = Fixture::new("twice");
    std::fs::create_dir_all(f.folder.with_file_name("0.157.0.stuck")).unwrap();
    f.stick();
    let out = f.run(&["codex"], true, &[]);
    assert!(out.status.success(), "{}", text(&out));
    let versions = f.versions();
    assert_eq!(versions.len(), 3, "{versions:?}");
    assert!(versions.iter().any(|v| v.starts_with("0.157.0.stuck.")), "{versions:?}");
}

#[test]
fn the_wrong_developer_team_is_refused_and_nothing_changes() {
    let f = Fixture::new("team");
    f.stick();
    let out = f.run(&["codex"], true, &[("FAKE_TEAM", "ABCDE12345")]);
    assert!(!out.status.success());
    let said = text(&out);
    assert!(said.contains("refusing") && said.contains("ABCDE12345") && said.contains("2DC432GLL2"), "{said}");
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn a_signature_that_does_not_verify_is_refused_and_nothing_changes() {
    let f = Fixture::new("sig");
    f.stick();
    let out = f.run(&["codex"], true, &[("FAKE_SIGN_STATUS", "1")]);
    assert!(!out.status.success());
    assert!(text(&out).contains("does not verify"), "{}", text(&out));
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn the_real_codesign_refuses_an_unsigned_folder() {
    let f = Fixture::new("real");
    f.stick();
    let out = f.run(&["codex"], false, &[]);
    assert!(!out.status.success());
    assert!(text(&out).contains("does not verify"), "{}", text(&out));
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn a_harness_that_already_answers_is_left_alone() {
    let f = Fixture::new("fine");
    let out = f.run(&["codex"], true, &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("nothing to repair"), "{}", text(&out));
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn a_dry_run_changes_nothing() {
    let f = Fixture::new("dry");
    f.stick();
    let out = f.run(&["--dry-run", "codex"], true, &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("dry run"), "{}", text(&out));
    assert_eq!(f.versions(), vec!["0.157.0"]);
}

#[test]
fn a_harness_with_no_known_team_or_no_cask_is_refused() {
    let f = Fixture::new("unknown");
    let out = f.run(&["opencode"], true, &[]);
    assert!(!out.status.success());
    assert!(text(&out).contains("no expected developer team"), "{}", text(&out));

    // `claude` here is not in a Caskroom: Claude Code's own installer.
    write_exe(&f.dir.join("share/claude/versions/2.1.282"), "#!/bin/sh\necho 2.1.282\n");
    std::os::unix::fs::symlink(f.dir.join("share/claude/versions/2.1.282"), f.bin_dir.join("claude")).unwrap();
    let out = f.run(&["claude"], true, &[]);
    assert!(!out.status.success());
    assert!(text(&out).contains("not inside a Homebrew cask"), "{}", text(&out));
}

/// The other cask agents in the table: program, cask, version, where the
/// program sits in the version folder, and the team that signs it. Written
/// out here a second time on purpose: a changed team in the script is a
/// changed trust decision, and has to be made twice.
const CASK_AGENTS: [(&str, &str, &str, &str, &str); 3] = [
    ("copilot", "copilot-cli", "1.0.129", "copilot", "VEKTX9H2N7"),
    ("kiro-cli", "kiro-cli", "3.14.0", "kirocli/bin/kiro-cli", "94KV3E626L"),
    ("junie", "junie", "4327.12", "Applications/junie.app/Contents/MacOS/junie", "2ZEFAR8TH3"),
];

#[test]
fn the_other_cask_agents_are_repaired_from_where_their_cask_puts_them() {
    // Side by side: each waits out a stall.
    std::thread::scope(|all| {
        for (program, cask, version, inside, team) in CASK_AGENTS {
            all.spawn(move || {
                let f = Fixture::cask(program, cask, version, inside);
                f.stick_one(inside);
                let out = f.run(&[program], true, &[("FAKE_TEAM", team)]);
                let said = text(&out);
                assert!(out.status.success(), "{program}: {said}");
                assert!(said.contains(&format!("team {team}")) && said.contains("repaired"), "{program}: {said}");
                assert_eq!(f.versions(), vec![version.to_string(), format!("{version}.stuck")], "{program}");
                let fresh = Command::new(f.bin_dir.join(program)).arg("--version").output().unwrap();
                assert!(fresh.status.success(), "{program} in place starts");
            });
        }
    });
}

#[test]
fn the_other_cask_agents_are_refused_under_any_team_but_their_own() {
    for (program, cask, version, inside, team) in CASK_AGENTS {
        let f = Fixture::cask(program, cask, version, inside);
        f.stick_one(inside);
        // A real team, and one this table trusts -- for another program.
        let out = f.run(&[program], true, &[("FAKE_TEAM", "2DC432GLL2")]);
        let said = text(&out);
        assert!(!out.status.success(), "{program}: {said}");
        assert!(said.contains("refusing") && said.contains("2DC432GLL2") && said.contains(team), "{program}: {said}");
        assert_eq!(f.versions(), vec![version], "{program}");
    }
}

/// kiro-cli keeps a hard link to its own binary outside the install folder
/// and starts its sessions through it. A repair puts a new file in the
/// folder; that link still names the old one, so "repaired" has to say so.
#[test]
fn a_repair_says_when_another_hard_link_still_names_the_old_file() {
    let (program, cask, version, inside, team) = CASK_AGENTS[1];
    let f = Fixture::cask("pinned", cask, version, inside);
    let pinned = f.dir.join("run/chat-cli-3.14.0");
    std::fs::create_dir_all(pinned.parent().unwrap()).unwrap();
    std::fs::hard_link(f.folder.join(inside), &pinned).unwrap();
    f.stick_one(inside);
    let out = f.run(&[program], true, &[("FAKE_TEAM", team)]);
    let said = text(&out);
    assert!(out.status.success() && said.contains("repaired"), "{said}");
    assert!(said.contains("1 other hard link"), "{said}");
}

/// Without one there is nothing to say.
#[test]
fn a_repair_says_nothing_of_hard_links_when_there_are_none() {
    let (program, cask, version, inside, team) = CASK_AGENTS[1];
    let f = Fixture::cask("unpinned", cask, version, inside);
    f.stick_one(inside);
    let said = text(&f.run(&[program], true, &[("FAKE_TEAM", team)]));
    assert!(said.contains("repaired") && !said.contains("hard link"), "{said}");
}

/// `agy` on PATH is an unsigned wrapper that starts the signed program by its
/// absolute path: checking the wrapper would check nothing, and a copy of it
/// would start the old, held file.
#[test]
fn antigravity_is_refused_with_the_reason() {
    let f = Fixture::cask("agy", "antigravity-cli", "1.6.4,1", ".homebrew-command-wrappers/agy");
    f.stick_one(".homebrew-command-wrappers/agy");
    let out = f.run(&["agy"], true, &[("FAKE_TEAM", "EQHXZ8M8AV")]);
    assert!(!out.status.success());
    assert!(text(&out).contains("wrapper"), "{}", text(&out));
    assert_eq!(f.versions(), vec!["1.6.4,1"]);
}

#[test]
fn the_usage_names_every_harness_in_the_table() {
    let out = Fixture::new("usage").run(&["--help"], true, &[]);
    for name in ["codex", "claude", "copilot", "kiro-cli", "junie"] {
        assert!(text(&out).contains(name), "{name}: {}", text(&out));
    }
}
