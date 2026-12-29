//! `.claude/skills/release/scripts/`: which address a released environment
//! listens on and where Tailscale Serve points: on loopback only, and on the
//! LAN, when the host's address there changes and when it does not.
//!
//! Nothing here reaches a real environment. The skill is copied into a
//! throwaway repository, `HOME` is a temporary directory, and every command
//! that knows about the network, launchd or Tailscale is a stub on `PATH`
//! over one small model: `addresses` is what the host has, `listening` is what
//! the last started daemon bound, `serve` is Serve's target. The stub daemon
//! refuses to start the way the real one does -- on an address the host does
//! not have, or on one address twice -- and the Tailscale URL answers only
//! while Serve's target listens. What answers is `page`, the daemon's real
//! login page unless a test puts another one there, and only on `/`: the stub
//! has no login, like the scripts, so the rest is refused.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const OLD: &str = "192.168.188.92";
const NEW: &str = "192.168.188.173";
const LOGIN_PAGE: &str = include_str!("../../../ui/login.html");

const DAEMON: &str = r#"#!/bin/bash
root="$2"; config="$root/.factory/config.yaml"
if [ "$3" = init ]; then
  mkdir -p "$root/.factory"
  printf 'version: 1\ninstance:\n  id: x\n  name: root\ndaemon:\n  interfaces:\n  - kind: cli\n  - kind: http\n    bind: 127.0.0.1:8787\n  tick_seconds: 5\nscopes:\n- name: root\n  path: .\n' > "$config"
  exit 0
fi
: > "$MODEL/listening"
for bind in $(sed -n 's/^ *bind: *\([^ ]*\).*/\1/p' "$config"); do
  host="${bind%:*}"
  if [ "$host" != 127.0.0.1 ] && ! grep -qx "$host" "$MODEL/addresses"; then echo "binding $bind: Can't assign requested address"; exit 1; fi
  if grep -qx "http://$bind" "$MODEL/listening"; then echo "binding $bind: Address already in use"; exit 1; fi
  echo "http://$bind" >> "$MODEL/listening"
done
echo started >> "$MODEL/starts"
echo $$ >> "$MODEL/pids"
exec sleep 120
"#;

const STUBS: &[(&str, &str)] = &[
    ("ifconfig", "#!/bin/sh\nwhile read -r a; do echo \"\tinet $a netmask 0xffffff00\"; done < \"$MODEL/addresses\"\n"),
    ("route", "#!/bin/sh\necho '  interface: en0'\n"),
    ("ipconfig", "#!/bin/sh\n[ -s \"$MODEL/addresses\" ] || exit 1\nhead -1 \"$MODEL/addresses\"\n"),
    ("lsof", "#!/bin/sh\nfor a in \"$@\"; do case $a in -iTCP@*) grep -qx \"${a#-iTCP@}\" \"$MODEL/held\"; exit $?;; esac; done\nexit 1\n"),
    (
        "curl",
        "#!/bin/sh\nfor url in \"$@\"; do :; done\n\
         case ${url#*://} in */) url=\"${url%/}\";; *) echo \"$url needs a login\" >> \"$MODEL/refused\"; exit 22;; esac\n\
         echo \"$url\" >> \"$MODEL/probes\"\n\
         case $url in https:*) url=\"$(cat \"$MODEL/serve\")\";; esac\n\
         grep -qx \"$url\" \"$MODEL/listening\" || exit 7\ncat \"$MODEL/page\"\n",
    ),
    (
        "tailscale",
        "#!/bin/sh\nif [ \"$1\" = status ]; then echo '{\"Self\":{\"DNSName\":\"host.example.ts.net.\"}}'; exit 0; fi\n\
         for target in \"$@\"; do :; done\necho \"$target\" > \"$MODEL/serve\"\n",
    ),
    (
        "launchctl",
        "#!/bin/bash\nif [ \"$1\" = print ] && [ -s \"$MODEL/starts\" ]; then echo 'state = running'; fi\n\
         if [ \"$1\" = kickstart ]; then\n\
         \"$HOME/.local/bin/factory-daemon\" --root \"$HOME/business-factory\" run >> \"$MODEL/launchd.log\" 2>&1 &\nfi\n",
    ),
    ("sleep", "#!/bin/sh\n[ \"$1\" = 0.1 ] && exec /bin/sleep 0.01\nexec /bin/sleep \"$@\"\n"),
    (
        "cargo",
        "#!/bin/sh\nmkdir -p \"$CARGO_TARGET_DIR/release\"\nfor b in factory factory-daemon; do ln -sf \"$(command -v stub-daemon)\" \"$CARGO_TARGET_DIR/release/$b\"; done\n",
    ),
    ("record", "#!/bin/sh\necho \"$*\" >> \"$MODEL/recorded\"\necho action-1\n"),
];

fn write_exe(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn skill() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.claude/skills/release")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// An `interfaces:` list the way production's config has it, and what is
/// around it.
fn config(interfaces: &str) -> String {
    format!("version: 1\ndaemon:\n  interfaces:\n  - kind: cli\n{interfaces}  tick_seconds: 5\nscopes: []\n")
}

/// `http` entries on these addresses, in this order.
fn on(binds: &[&str]) -> String {
    binds.iter().map(|bind| format!("  - kind: http\n    bind: {bind}\n")).collect()
}

/// One set of stubs and one daemon for every fixture: macOS checks a new
/// executable the first time it runs, which under load takes seconds each.
/// They hold no state -- that is each fixture's own `$MODEL`.
fn stubs() -> &'static Path {
    static STUB_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    STUB_DIR.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("release-scripts-stubs");
        let staged = dir.with_extension(uuid::Uuid::new_v4().to_string());
        for (name, body) in STUBS.iter().chain(&[("stub-daemon", DAEMON)]) {
            write_exe(&staged.join(name), body);
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&staged, &dir).unwrap();
        dir
    })
}

struct Host {
    dir: PathBuf,
}

impl Host {
    fn new(addresses: &[&str]) -> Self {
        let host = Self { dir: std::env::temp_dir().join(format!("factory-release-{}", uuid::Uuid::new_v4())) };
        let scripts = host.dir.join("repo/.claude/skills/release/scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        for entry in std::fs::read_dir(skill().join("scripts")).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), scripts.join(entry.file_name())).unwrap();
            }
        }
        std::fs::write(host.dir.join("envs.conf"), "production 8790 any isolated\nstaging 8791 any company\n").unwrap();
        std::fs::create_dir_all(host.dir.join("model")).unwrap();
        for file in ["listening", "held", "serve", "probes", "starts", "pids", "recorded"] {
            std::fs::write(host.model(file), "").unwrap();
        }
        host.shows(LOGIN_PAGE);
        host.has_addresses(addresses);
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "skill"],
        ] {
            assert!(host.command("git").arg("-C").arg(host.dir.join("repo")).args(args).status().unwrap().success());
        }
        host
    }

    fn model(&self, file: &str) -> PathBuf {
        self.dir.join("model").join(file)
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.model(file)).unwrap()
    }

    fn has_addresses(&self, addresses: &[&str]) {
        let lines: String = addresses.iter().map(|a| format!("{a}\n")).collect();
        std::fs::write(self.model("addresses"), lines).unwrap();
    }

    /// What `/` answers from now on.
    fn shows(&self, page: &str) {
        std::fs::write(self.model("page"), page).unwrap();
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", stubs().display()))
            .env("HOME", &self.dir)
            .env("MODEL", self.dir.join("model"))
            .env("FACTORY_ENVS", self.dir.join("envs"))
            .env("FACTORY_ENVS_CONF", self.dir.join("envs.conf"))
            .env("FACTORY_RELEASE_ROOT", self.dir.join("business-factory"))
            // Not a service that exists, should the stub ever not be found.
            .env("FACTORY_LAUNCHD_LABEL", "example.invalid.release-scripts-test")
            .env("FACTORY_RECORD_CLI", stubs().join("record"));
        cmd
    }

    fn script(&self, name: &str, args: &[&str]) -> Output {
        let path = self.dir.join("repo/.claude/skills/release/scripts").join(name);
        self.command("bash").arg(path).args(args).output().unwrap()
    }

    fn release(&self, env: &str, extra: &[&str]) -> Output {
        let repo = self.dir.join("repo");
        self.script("release.sh", &[&[env, repo.to_str().unwrap()], extra].concat())
    }

    fn env_file(&self, env: &str, file: &str) -> PathBuf {
        self.dir.join("envs").join(env).join(file)
    }

    /// Production as an earlier release left it: installed, not running.
    fn production(&self, released_on: &str, interfaces: &str) {
        for dir in ["bin", "root/.factory"] {
            std::fs::create_dir_all(self.env_file("production", dir)).unwrap();
        }
        std::os::unix::fs::symlink(stubs().join("stub-daemon"), self.env_file("production", "bin/factory-daemon")).unwrap();
        std::fs::write(self.production_config(), config(interfaces)).unwrap();
        std::fs::write(
            self.env_file("production", "RELEASED"),
            format!(
                "env: production\ncommit: 17a535bc4\nbind: {released_on}\nport: 8790\n\
                 lan_url: http://{released_on}:8790\nreleased_at: 2026-09-25T15:11:41Z\n"
            ),
        )
        .unwrap();
    }

    /// The company instance: installed, with this config, not running.
    fn company(&self, interfaces: &str) -> PathBuf {
        let file = self.dir.join("business-factory/.factory/config.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, config(interfaces)).unwrap();
        let bin = self.dir.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(stubs().join("stub-daemon"), bin.join("factory-daemon")).unwrap();
        file
    }

    /// Nothing listens on the LAN, nothing asked for an address there, and
    /// Serve points at loopback.
    fn is_off_the_lan(&self, port: u16, when: &str) {
        assert_eq!(self.read("listening"), format!("http://127.0.0.1:{port}\n"), "{when}");
        assert_eq!(self.read("serve"), format!("http://127.0.0.1:{port}\n"), "{when}");
        let probes = self.read("probes");
        assert!(probes.lines().any(|url| url == format!("https://host.example.ts.net:{port}")), "{when}: {probes}");
        assert!(!probes.contains("192.168."), "{when}: the LAN was probed: {probes}");
    }

    fn production_config(&self) -> PathBuf {
        self.env_file("production", "root/.factory/config.yaml")
    }

    fn released(&self) -> String {
        std::fs::read_to_string(self.env_file("production", "RELEASED")).unwrap()
    }

    /// `http_binds.py` on `before`: the file afterwards, and how it ended.
    fn binds(&self, before: &str, args: &[&str]) -> (String, Output) {
        let file = self.dir.join("case.yaml");
        std::fs::write(&file, before).unwrap();
        let output = self
            .command("python3")
            .arg(skill().join("scripts/http_binds.py"))
            .arg(args[0])
            .arg(&file)
            .args(&args[1..])
            .output()
            .unwrap();
        (std::fs::read_to_string(&file).unwrap(), output)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Only the stub daemons this fixture started.
        for pid in std::fs::read_to_string(self.model("pids")).unwrap_or_default().split_whitespace() {
            let _ = Command::new("kill").arg(pid).stderr(std::process::Stdio::null()).status();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const LOOPBACK_NOTE: &str = "             # loopback: Tailscale Serve proxies to this one";

#[test]
fn a_loopback_only_release_owns_one_loopback_entry_and_takes_the_lan_entry_out() {
    let host = Host::new(&[NEW]);
    let (ours, lan) = ("127.0.0.1:8791", format!("{OLD}:8791"));
    let cases = [
        ("as it is", on(&[ours]), on(&[ours])),
        ("what `init` writes", on(&["127.0.0.1:8787"]), on(&[ours])),
        ("no bind of its own", "  - kind: http\n".into(), on(&[ours])),
        ("no http entry", String::new(), format!("  - kind: http{LOOPBACK_NOTE}\n    bind: {ours}\n")),
        ("both", on(&[&lan, ours]), on(&[ours])),
        ("both, the other way round", on(&[ours, &lan]), on(&[ours])),
        ("a LAN entry alone", on(&[&lan]), on(&[ours])),
        ("a wildcard", on(&["0.0.0.0:8791"]), on(&[ours])),
        ("two outward ones", on(&["0.0.0.0:8791", &lan, ours]), on(&[ours])),
        ("another port before", on(&[&format!("{OLD}:8790"), "127.0.0.1:8790"]), on(&[ours])),
        ("somebody's own ports", on(&[&lan, ours, "127.0.0.1:9999", "10.0.0.7:9998"]), on(&[ours, "127.0.0.1:9999", "10.0.0.7:9998"])),
        (
            "comments around it",
            format!("  # one\n  - kind: http   # LAN\n    bind: {lan}\n  # two\n{}  # three\n", on(&[ours])),
            format!("  # one\n  # two\n{}  # three\n", on(&[ours])),
        ),
    ];
    for (name, before, after) in cases {
        let (written, output) = host.binds(&config(&before), &["release", "127.0.0.1", "8791"]);
        assert!(output.status.success(), "{name}: {}", stderr(&output));
        assert_eq!(written, config(&after), "{name}");
        let (again, _) = host.binds(&written, &["release", "127.0.0.1", "8791"]);
        assert_eq!(again, written, "{name}: a second release changes nothing");
    }
}

#[test]
fn only_an_entry_on_the_environments_own_port_puts_it_on_the_lan() {
    let host = Host::new(&[NEW]);
    let lan = format!("{OLD}:8791");
    let cases = [
        ("loopback", on(&["127.0.0.1:8791"]), ""),
        ("loopback, spelled otherwise", on(&["localhost:8791", "\"[::1]:8791\""]), ""),
        ("what `init` writes", on(&["127.0.0.1:8787"]), ""),
        ("no http entry", String::new(), ""),
        ("both", on(&["127.0.0.1:8791", &lan]), OLD),
        ("the LAN alone", on(&[&lan]), OLD),
        ("a wildcard", on(&["0.0.0.0:8791"]), "0.0.0.0"),
        ("another port before", on(&[&format!("{OLD}:8790"), "127.0.0.1:8790"]), OLD),
        ("somebody's own port", on(&["127.0.0.1:8791", "10.0.0.7:9998"]), ""),
    ];
    for (name, interfaces, expected) in cases {
        let (_, output) = host.binds(&config(&interfaces), &["lan", "8791"]);
        assert!(output.status.success(), "{name}: {}", stderr(&output));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected, "{name}");
    }
    // Not knowing is an error, never "it is not on the LAN".
    let (_, output) = host.binds(&config("  - { kind: http, bind: 0.0.0.0:8791 }\n"), &["lan", "8791"]);
    assert!(!output.status.success());
}

#[test]
fn a_release_on_the_lan_owns_that_entry_and_one_loopback_entry_and_no_other_line() {
    let host = Host::new(&[NEW]);
    let both = |note: &str| {
        config(&format!("  - kind: http\n    bind: {NEW}:8791\n  - kind: http{note}\n    bind: 127.0.0.1:8791\n"))
    };
    let cases = [
        ("what `init` writes", config("  - kind: http\n    bind: 127.0.0.1:8787\n"), both(LOOPBACK_NOTE)),
        ("no bind of its own", config("  - kind: http\n"), both(LOOPBACK_NOTE)),
        ("no http entry", config(""), both(LOOPBACK_NOTE)),
        ("a LAN entry alone", config(&format!("  - kind: http\n    bind: {OLD}:8791\n")), both(LOOPBACK_NOTE)),
        ("a wildcard", config("  - kind: http\n    bind: 0.0.0.0:8791\n"), both(LOOPBACK_NOTE)),
        ("both, bare", config(&format!("  - kind: http\n    bind: {OLD}:8791\n  - kind: http\n    bind: 127.0.0.1:8791\n")), both("")),
        ("another port before", config(&format!("  - kind: http\n    bind: {OLD}:8790\n  - kind: http\n    bind: 127.0.0.1:8790\n")), both("")),
        ("loopback alone", config("  - kind: http\n    bind: 127.0.0.1:8791\n"), both("")),
        (
            "somebody's own loopback port",
            config(&format!("  - kind: http\n    bind: {OLD}:8791\n  - kind: http\n    bind: 127.0.0.1:9999\n")),
            config(&format!(
                "  - kind: http\n    bind: {NEW}:8791\n  - kind: http{LOOPBACK_NOTE}\n    bind: 127.0.0.1:8791\n  - kind: http\n    bind: 127.0.0.1:9999\n"
            )),
        ),
        (
            "somebody's own LAN port",
            config(&on(&["127.0.0.1:8791", "10.0.0.7:9998"])),
            config(&on(&[&format!("{NEW}:8791"), "127.0.0.1:8791", "10.0.0.7:9998"])),
        ),
    ];
    for (name, before, after) in cases {
        let (written, output) = host.binds(&before, &["release", NEW, "8791"]);
        assert!(output.status.success(), "{name}: {}", stderr(&output));
        assert_eq!(written, after, "{name}");
        let (again, _) = host.binds(&written, &["release", NEW, "8791"]);
        assert_eq!(again, written, "{name}: a second release changes nothing");
    }
}

/// The company instance's own file, as it has been since 2026-12-24: comments
/// between the entries, and an environment health check that is also spelled
/// `- kind: http`.
#[test]
fn a_release_keeps_the_company_configs_comments_and_health_checks() {
    let host = Host::new(&[NEW]);
    let live = |lan: &str| {
        format!(
            "version: 1\n# interfaces: not this one\ndaemon:\n  task_store: sqlite\n  interfaces:\n    - kind: cli              # socket\n    \
             - kind: http\n      bind: {lan}:8791   # the LAN\n    # Tailscale Serve proxies to this one.\n    \
             - kind: http             # loopback\n      bind: 127.0.0.1:8791\n  tick_seconds: 5\nscope:\n  environments:\n    \
             - name: site\n      checks:\n        - kind: http\n          path: /\n"
        )
    };
    let (written, output) = host.binds(&live(OLD), &["release", NEW, "8791"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(written, live(NEW));
}

#[test]
fn a_config_that_cannot_be_edited_safely_is_refused_and_left_alone() {
    let host = Host::new(&[NEW]);
    let cases: [(&str, String, &[&str], &str); 7] = [
        ("twice on one address", config(&on(&[&format!("{NEW}:8791")]).repeat(2)), &["release", NEW, "8791"], "two http interfaces"),
        ("twice on loopback", config(&on(&["127.0.0.1:8791"]).repeat(2)), &["release", "127.0.0.1", "8791"], "two http interfaces"),
        ("flow style", config("  - { kind: http, bind: 127.0.0.1:8791 }\n"), &["release", NEW, "8791"], "several lines"),
        ("no list", "version: 1\ndaemon:\n  tick_seconds: 5\n".into(), &["release", NEW, "8791"], "interfaces"),
        ("rebind of a wildcard", config(&on(&["0.0.0.0:8790"])), &["rebind", OLD, NEW], "no http interface listens on"),
        ("rebind of loopback", config(&on(&["127.0.0.1:8790"])), &["rebind", OLD, NEW], "no http interface listens on"),
        (
            "rebind onto a taken address",
            config(&on(&[&format!("{OLD}:8790"), &format!("{NEW}:8790")])),
            &["rebind", OLD, NEW],
            "two http interfaces",
        ),
    ];
    for (name, before, args, why) in cases {
        let (written, output) = host.binds(&before, args);
        assert!(!output.status.success(), "{name}");
        assert!(stderr(&output).contains(why), "{name}: {}", stderr(&output));
        assert_eq!(written, before, "{name}");
    }
}

/// The mode has no option to remember: whatever the scripts do to such an
/// environment, and whatever address the host gets, it stays off the LAN.
#[test]
fn a_loopback_only_environment_stays_so_through_every_script() {
    let loopback = on(&["127.0.0.1:8790"]);
    let host = Host::new(&[NEW]);
    host.production("127.0.0.1", &loopback);

    let output = host.script("ensure.sh", &["production"]);
    assert!(output.status.success(), "{}", stderr(&output));
    host.is_off_the_lan(8790, "ensure.sh starts it");
    let output = host.script("ensure.sh", &["production"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("already running"), "{}", stderr(&output));
    host.is_off_the_lan(8790, "ensure.sh finds it running");
    assert!(!host.read("recorded").contains("LAN"), "the receipts name no LAN probe: {}", host.read("recorded"));

    // Another lease, and then no address at all.
    for addresses in [&[OLD][..], &[]] {
        host.has_addresses(addresses);
        let output = host.release("production", &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(stderr(&output).contains("not on the LAN"), "{}", stderr(&output));
        host.is_off_the_lan(8790, "release.sh");
        assert!(host.script("stop.sh", &["production"]).status.success());
        let output = host.script("ensure.sh", &["production"]);
        assert!(output.status.success(), "{}", stderr(&output));
        host.is_off_the_lan(8790, "ensure.sh after a release");
    }
    assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config(&loopback));
    let released = host.released();
    assert!(released.contains("\nbind: 127.0.0.1\n") && released.contains("\nlan_url: http://127.0.0.1:8790\n"), "{released}");
    let output = host.script("status.sh", &["production"]);
    let line = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(line.contains(" up ") && line.contains("local http://127.0.0.1:8790"), "{line}");
    host.is_off_the_lan(8790, "status.sh");

    // The company instance, which launchd starts and `env_bind` used to put
    // on the LAN whatever its config said.
    let loopback = on(&["127.0.0.1:8791"]);
    let host = Host::new(&[NEW]);
    let company = host.company(&loopback);
    for step in ["starts", "finds running"] {
        let output = host.script("ensure.sh", &["staging"]);
        assert!(output.status.success(), "{step}: {}", stderr(&output));
        host.is_off_the_lan(8791, step);
    }
    assert_eq!(host.read("starts"), "started\n");
    let output = host.release("staging", &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    host.is_off_the_lan(8791, "release.sh");
    assert_eq!(std::fs::read_to_string(&company).unwrap(), config(&loopback));
}

/// As production was on 2026-12-29: taken off the LAN by hand, with RELEASED
/// still naming the address, once still there and once gone.
#[test]
fn a_released_lan_address_does_not_put_an_environment_back_on_the_lan() {
    let loopback = on(&["127.0.0.1:8790"]);
    for addresses in [&[OLD][..], &[NEW]] {
        let host = Host::new(addresses);
        host.production(OLD, &loopback);
        let output = host.script("ensure.sh", &["production"]);
        assert!(output.status.success(), "{addresses:?}: {}", stderr(&output));
        host.is_off_the_lan(8790, "ensure.sh");
        let output = host.release("production", &[]);
        assert!(output.status.success(), "{addresses:?}: {}", stderr(&output));
        host.is_off_the_lan(8790, "release.sh");
        assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config(&loopback), "{addresses:?}");
        assert!(host.released().contains("\nbind: 127.0.0.1\n"), "{}", host.released());
    }
}

#[test]
fn bind_is_how_an_environment_gets_on_the_lan_and_off_it() {
    let host = Host::new(&[NEW]);
    let both = on(&[&format!("{NEW}:8790"), "127.0.0.1:8790"]);
    host.production("127.0.0.1", &on(&["127.0.0.1:8790"]));
    let written = || std::fs::read_to_string(host.production_config()).unwrap();

    // Refused before anything is built, written or stopped.
    for wrong in ["0.0.0.0", "0", "::", "[::]", "*", "::1", "127.0.0.2", ""] {
        let output = host.release("production", &["--bind", wrong]);
        assert!(!output.status.success(), "--bind {wrong:?}");
        assert_eq!(written(), config(&on(&["127.0.0.1:8790"])), "--bind {wrong:?}");
    }
    assert_eq!(host.read("starts"), "");

    // Asked for once, kept by the next release.
    for extra in [&["--bind", NEW][..], &[]] {
        let output = host.release("production", extra);
        assert!(output.status.success(), "{extra:?}: {}", stderr(&output));
        assert_eq!(written(), config(&both), "{extra:?}");
        assert_eq!(host.read("listening"), format!("http://{NEW}:8790\nhttp://127.0.0.1:8790\n"), "{extra:?}");
        assert_eq!(host.read("serve"), "http://127.0.0.1:8790\n", "{extra:?}");
        assert!(host.released().contains(&format!("\nbind: {NEW}\n")), "{extra:?}: {}", host.released());
    }

    // And off again, for good.
    std::fs::write(host.model("probes"), "").unwrap();
    for extra in [&["--bind", "localhost"][..], &[]] {
        let output = host.release("production", extra);
        assert!(output.status.success(), "{extra:?}: {}", stderr(&output));
        assert_eq!(written(), config(&on(&["127.0.0.1:8790"])), "{extra:?}");
        host.is_off_the_lan(8790, "taken off");
    }
}

#[test]
fn every_kind_of_release_on_the_lan_listens_on_both_and_points_serve_at_loopback() {
    // A fresh ad-hoc environment, which is on the LAN only when told to be.
    let host = Host::new(&[NEW]);
    let output = host.release("review-0", &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let listening = host.read("listening");
    assert!(listening.starts_with("http://127.0.0.1:88") && listening.lines().count() == 1, "{listening}");
    assert!(!host.read("probes").contains(NEW), "{}", host.read("probes"));

    let host = Host::new(&[NEW]);
    let output = host.release("review-1", &["--bind", NEW, "--scope", "demo=/tmp/demo"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let written = std::fs::read_to_string(host.env_file("review-1", "root/.factory/config.yaml")).unwrap();
    assert!(written.contains("  name: review-1\n") && written.contains("- name: demo\n  path: /tmp/demo"), "{written}");
    assert!(!written.contains("8787"), "{written}");
    assert_eq!(host.read("listening").lines().count(), 2);
    assert!(host.read("serve").starts_with("http://127.0.0.1:88"), "{}", host.read("serve"));

    // Production, last released before it had a loopback interface.
    let host = Host::new(&[NEW]);
    host.production(OLD, &format!("  - kind: http\n    bind: {OLD}:8790\n"));
    let output = host.release("production", &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(host.read("listening"), format!("http://{NEW}:8790\nhttp://127.0.0.1:8790\n"));
    assert_eq!(host.read("serve"), "http://127.0.0.1:8790\n");
    let probes = host.read("probes");
    for url in ["https://host.example.ts.net:8790", &format!("http://{NEW}:8790")] {
        assert!(probes.lines().any(|probe| probe == url), "{url} was not probed: {probes}");
    }
    assert!(host.released().contains(&format!("bind: {NEW}\n")) && host.released().contains(&format!("lan_url: http://{NEW}:8790\n")));

    // The company instance, with two bare entries: the shape that used to end
    // with both on the LAN address and a daemon that did not start.
    let host = Host::new(&[NEW]);
    host.company(&on(&[&format!("{OLD}:8791"), "127.0.0.1:8791"]));
    let output = host.release("staging", &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(host.read("listening"), format!("http://{NEW}:8791\nhttp://127.0.0.1:8791\n"));
    assert_eq!(host.read("serve"), "http://127.0.0.1:8791\n");
}

/// Nobody the scripts could log in as: they ask the one address that answers
/// without a login, and take what is there for Factory only when it is.
#[test]
fn an_environment_is_up_when_factorys_own_start_page_answers() {
    let host = Host::new(&[NEW]);
    host.production("127.0.0.1", &on(&["127.0.0.1:8790"]));
    let status = || String::from_utf8_lossy(&host.script("status.sh", &["production"]).stdout).into_owned();
    let hint = "production has no password yet";

    // Behind a login, and as the UI itself, which a daemon older than the
    // login shows to everybody.
    for page in [LOGIN_PAGE, include_str!("../../../ui/index.html")] {
        host.shows(page);
        let output = host.release("production", &[]);
        assert!(output.status.success(), "{}", stderr(&output));
        assert!(!stderr(&output).contains(hint), "{}", stderr(&output));
        assert!(status().contains(" up "), "{}", status());
    }

    // The first release that has a login: it is up, and nobody gets in.
    let unset = LOGIN_PAGE.replace(r#"data-login="ask""#, r#"data-login="unset""#);
    assert_ne!(unset, LOGIN_PAGE);
    host.shows(&unset);
    let output = host.release("production", &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains(hint), "{}", stderr(&output));
    let socket = host.env_file("production", "root/.factory/factory.sock");
    assert!(stderr(&output).contains(&format!("--socket {} login set-password", socket.display())), "{}", stderr(&output));
    assert!(!host.model("refused").exists(), "asked for more than `/`: {}", host.read("refused"));

    // Some other server on the port.
    host.shows("<!doctype html><title>It works!</title>");
    assert!(status().contains(" wedged "), "{}", status());
    assert!(!host.script("ensure.sh", &["production"]).status.success());
    let output = host.release("production", &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("production did not come up"), "{}", stderr(&output));
}

#[test]
fn a_release_refuses_a_loopback_port_something_else_holds() {
    let host = Host::new(&[NEW]);
    std::fs::write(host.model("held"), "127.0.0.1:8790\n").unwrap();
    let output = host.release("production", &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("127.0.0.1:8790 is still held"), "{}", stderr(&output));
    assert_eq!(host.read("starts"), "");
}

#[test]
fn ensure_moves_an_isolated_environment_off_an_address_the_host_lost() {
    // Without a loopback interface, as production is until its next release:
    // Serve has to stay on the LAN address, there is nothing else to reach.
    let host = Host::new(&[NEW]);
    host.production(OLD, &format!("  - kind: http\n    bind: {OLD}:8790\n"));
    let output = host.script("ensure.sh", &["production"]);
    let said = stderr(&output);
    assert!(output.status.success(), "{said}");
    assert!(said.contains(&format!("production rebound from {OLD}, which this host no longer has, to {NEW}")), "{said}");
    assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config(&format!("  - kind: http\n    bind: {NEW}:8790\n")));
    assert_eq!(
        host.released(),
        format!("env: production\ncommit: 17a535bc4\nbind: {NEW}\nport: 8790\nlan_url: http://{NEW}:8790\nreleased_at: 2026-09-25T15:11:41Z\n")
    );
    assert_eq!(host.read("serve"), format!("http://{NEW}:8790\n"));
    assert!(said.contains("no loopback interface until its next release"), "{said}");
    assert!(host.read("recorded").contains(&format!("rebind it from {OLD}")), "the receipt names the move: {}", host.read("recorded"));

    // With one, the LAN entry moves and Serve goes to loopback.
    let host = Host::new(&[NEW]);
    let both = |lan: &str| on(&[&format!("{lan}:8790"), "127.0.0.1:8790"]);
    host.production(OLD, &both(OLD));
    let output = host.script("ensure.sh", &["production"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config(&both(NEW)));
    assert_eq!(host.read("serve"), "http://127.0.0.1:8790\n");

    // The next lease finds it running: it says what to do and restarts nothing.
    host.has_addresses(&[OLD]);
    std::fs::write(host.model("listening"), "http://127.0.0.1:8790\n").unwrap();
    let output = host.script("ensure.sh", &["production"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("stop.sh production, then ensure.sh production"), "{}", stderr(&output));
    assert_eq!(host.read("starts"), "started\n");
    assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config(&both(NEW)));
}

#[test]
fn ensure_keeps_every_address_it_has_no_reason_to_leave() {
    // Still there, though the default route is on another one by now.
    let host = Host::new(&[NEW, OLD]);
    host.production(OLD, &format!("  - kind: http\n    bind: {OLD}:8790\n"));
    let (config_before, released_before) = (std::fs::read_to_string(host.production_config()).unwrap(), host.released());
    let output = host.script("ensure.sh", &["production"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!stderr(&output).contains("rebound"), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config_before);
    assert_eq!(host.released(), released_before);

    // Gone, with nowhere to go: no address at all, a tailnet one, a public
    // one, a self-assigned one. None of those is a LAN to move to.
    for elsewhere in [&[][..], &["100.101.102.103"], &["203.0.113.7"], &["169.254.10.20"]] {
        let host = Host::new(elsewhere);
        host.production(OLD, &format!("  - kind: http\n    bind: {OLD}:8790\n"));
        let output = host.script("ensure.sh", &["production"]);
        assert_eq!(output.status.code(), Some(1), "{elsewhere:?}");
        assert!(stderr(&output).contains("no other private LAN address"), "{elsewhere:?}: {}", stderr(&output));
        assert_eq!(std::fs::read_to_string(host.production_config()).unwrap(), config_before, "{elsewhere:?}");
        assert_eq!(host.released(), released_before, "{elsewhere:?}");
        assert_eq!(host.read("starts"), "", "{elsewhere:?}");
        assert_eq!(host.read("serve"), "", "{elsewhere:?}");
    }

    // A config that no longer says what RELEASED says is not widened or
    // narrowed on the way: it is left, and not started.
    let host = Host::new(&[NEW]);
    host.production(OLD, "  - kind: http\n    bind: 0.0.0.0:8790\n");
    let output = host.script("ensure.sh", &["production"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("could not rebind"), "{}", stderr(&output));
    assert!(std::fs::read_to_string(host.production_config()).unwrap().contains("0.0.0.0:8790"));
    assert_eq!(host.released(), released_before);
    assert_eq!(host.read("starts"), "");
}
