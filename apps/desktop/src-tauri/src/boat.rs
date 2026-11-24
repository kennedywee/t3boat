//! Thin wrapper over the user's own Boat CLI. Uses its existing login; never stores Boat credentials.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use crate::process::command;

#[derive(Clone, Debug)]
pub struct Boat {
    bin: PathBuf,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Sandbox {
    pub id: String,
    pub state: String,
    #[serde(rename = "type", default)]
    pub size: Option<String>,
    pub stopped_at: Option<chrono::DateTime<chrono::Utc>>,
    /// When Boat stops it on its own; none without a lifetime or while stopped.
    pub archive_after: Option<chrono::DateTime<chrono::Utc>>,
    pub ttl_seconds: Option<u64>,
}

impl Sandbox {
    /// When Boat stops it on its own, for a trial lifetime this app set. One the user set
    /// themselves is theirs to keep.
    pub fn trial_deadline(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.archive_after.filter(|_| self.ttl_seconds == Some(TRIAL_TTL_SECS))
    }
}

/// A sandbox as `boat list` describes it, for sandboxes t3boat shows but does not manage.
/// Field names match Boat's JSON and the UI's `BoatSandbox`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SandboxSummary {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub state: String,
    #[serde(rename = "type", default)]
    pub size: Option<String>,
    #[serde(default)]
    pub vcpu: Option<u32>,
    #[serde(rename = "memoryGB", default)]
    pub memory_gb: Option<f64>,
    #[serde(rename = "createdAt", default)]
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    /// A t3boat machine that another computer created: this one can add it. Set by the app.
    #[serde(skip_deserializing)]
    pub adoptable: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub identifier: Option<String>,
    pub signed_in: bool,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResult {
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub dollars: f64,
    pub seconds: u64,
}

/// A pending browser sign-in: the page that completes it, and the code that page may ask for.
#[derive(Clone, Debug)]
pub struct SignIn {
    pub url: String,
    pub code: Option<String>,
}

/// Boat's answer when a free trial asks for a sandbox without auto-stop.
const TRIAL_REFUSAL: &str = "trial_auto_stop_required";
/// The longest auto-stop Boat's free trial allows (2 hours); `watchdog.mjs` renews it.
const TRIAL_TTL_SECS: u64 = 7200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    Resumed,
    /// Boat deleted the stopped sandbox's disk: it keeps one 14 days.
    DataExpired,
}

#[derive(Clone, Debug, Default)]
pub struct Starts {
    pub used_today: u64,
    pub limit_today: u64,
}

impl Boat {
    /// Finds the CLI the Boat installer puts in `~/.ascii/bin`, else on PATH.
    pub fn locate() -> Option<Self> {
        let exe = if cfg!(windows) { "boat.exe" } else { "boat" };
        let installed = dirs::home_dir().map(|h| h.join(".ascii").join("bin").join(exe));
        installed
            .filter(|p| p.is_file())
            .or_else(|| which::which("boat").ok())
            .map(|bin| Self { bin })
    }

    #[cfg(test)]
    pub fn at(bin: PathBuf) -> Self {
        Self { bin }
    }

    /// Runs the CLI; returns whether it succeeded, stdout and stderr.
    async fn output(&self, args: &[&str], timeout: Duration) -> Result<(bool, String, String)> {
        let mut cmd = command(&self.bin);
        // `--json` first: anything after `--` belongs to the remote command, and a nested
        // subcommand (`snapshot rm`) is only read as one with no option before it.
        cmd.arg("--json")
            .args(args)
            .env("BOAT_NO_UPDATE", "1")
            .kill_on_drop(true);
        // Only the subcommand goes into errors: arguments can hold scripts.
        let sub = args.first().copied().unwrap_or_default();
        let out = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| anyhow!("boat {sub} timed out"))?
            .with_context(|| format!("running boat {sub}"))?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    async fn run(&self, args: &[&str], timeout: Duration) -> Result<String> {
        let (ok, stdout, stderr) = self.output(args, timeout).await?;
        if !ok {
            let sub = args.first().copied().unwrap_or_default();
            bail!("boat {sub} failed: {}", said(&stdout, &stderr));
        }
        Ok(stdout)
    }

    /// The CLI prints JSON lines for long operations; the last line is the result.
    fn last_json(out: &str) -> Result<Value> {
        let line = out
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('{'))
            .ok_or_else(|| anyhow!("boat printed no JSON: {out}"))?;
        Ok(serde_json::from_str(line)?)
    }

    pub async fn account(&self) -> Result<Account> {
        let v = Self::last_json(&self.run(&["status"], Duration::from_secs(20)).await?)?;
        Ok(serde_json::from_value(v["account"].clone())?)
    }

    /// Returns the new sandbox's id. `snapshot`: the saved snapshot its disk starts from.
    /// Runs `args` without Boat's auto-stop, as machines run: the watchdog decides when they
    /// sleep. Boat's free trial refuses that, so there it runs them with the longest auto-stop
    /// the trial allows; the watchdog keeps pushing that deadline while the machine is up.
    /// Asked of Boat every time, so a trial upgraded to a plan needs nothing more.
    async fn output_without_auto_stop(&self, args: &[&str], timeout: Duration) -> Result<(bool, String, String)> {
        let out = self.output(&[args, &["--no-auto-stop"]].concat(), timeout).await?;
        if out.0 || !said(&out.1, &out.2).contains(TRIAL_REFUSAL) {
            return Ok(out);
        }
        tracing::info!("Boat trial: boat {} with a {TRIAL_TTL_SECS} s auto-stop", args[0]);
        let ttl = TRIAL_TTL_SECS.to_string();
        self.output(&[args, &["--ttl", &ttl]].concat(), timeout).await
    }

    pub async fn create(&self, name: &str, size: &str, snapshot: Option<&str>) -> Result<String> {
        let mut args = vec!["new", "--name", name, "--type", size];
        args.extend(snapshot.into_iter().flat_map(|s| ["--from", s]));
        let (ok, stdout, stderr) = self.output_without_auto_stop(&args, Duration::from_secs(300)).await?;
        if !ok {
            bail!("boat new failed: {}", said(&stdout, &stderr));
        }
        let v = Self::last_json(&stdout)?;
        let id = v["id"].as_str().ok_or_else(|| anyhow!("boat new returned no id"))?;
        Ok(id.to_owned())
    }

    pub async fn info(&self, id: &str) -> Result<Sandbox> {
        let v = Self::last_json(&self.run(&["info", id], Duration::from_secs(20)).await?)?;
        Ok(serde_json::from_value(v["sandbox"].clone())?)
    }

    pub async fn list(&self) -> Result<Vec<Sandbox>> {
        let v = Self::last_json(&self.run(&["list", "--all"], Duration::from_secs(20)).await?)?;
        Ok(serde_json::from_value(v["sandboxes"].clone())?)
    }

    /// Every sandbox on the account, with what the UI shows for one t3boat does not manage.
    pub async fn summaries(&self) -> Result<Vec<SandboxSummary>> {
        let v = Self::last_json(&self.run(&["list", "--all"], Duration::from_secs(20)).await?)?;
        Ok(serde_json::from_value(v["sandboxes"].clone())?)
    }

    /// Starts a stopped sandbox with Boat's own auto-stop, as `boat resume` does by default.
    /// Not for machines: they resume through `resume`, onto their size and without auto-stop.
    pub async fn start(&self, id: &str) -> Result<()> {
        self.run(&["resume", id], Duration::from_secs(300)).await.map(drop)
    }

    /// Stops a sandbox; its disk stays, as for a sleeping machine.
    pub async fn stop(&self, id: &str) -> Result<()> {
        self.run(&["stop", id], Duration::from_secs(120)).await.map(drop)
    }

    /// Gone only when Boat's own list confirms it: one bad answer must not retire a machine.
    pub async fn confirmed_gone(&self, id: &str) -> bool {
        matches!(self.list().await, Ok(l) if l.iter().all(|s| s.id != id))
    }

    /// Resumes onto `size`, which is how a machine changes size.
    pub async fn resume(&self, id: &str, size: &str) -> Result<Resume> {
        let (ok, stdout, stderr) =
            self.output_without_auto_stop(&["resume", id, "--type", size], Duration::from_secs(300)).await?;
        let said = said(&stdout, &stderr);
        match ok {
            true => Ok(Resume::Resumed),
            false if said.contains("snapshot_data_expired") => Ok(Resume::DataExpired),
            false => bail!("boat resume failed: {said}"),
        }
    }

    /// Saves the sandbox's disk as `name`, replacing one of that name. A stopped sandbox stays
    /// stopped and bills nothing for it.
    pub async fn save_snapshot(&self, id: &str, name: &str) -> Result<()> {
        self.run(&["snapshot", id, name], Duration::from_secs(10 * 60)).await.map(drop)
    }

    pub async fn delete_snapshot(&self, name: &str) -> Result<()> {
        self.run(&["snapshot", "rm", name], Duration::from_secs(60)).await.map(drop)
    }

    /// The saved snapshots' names. A row without one fails: it must never pass as proof of absence.
    pub async fn named_snapshots(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Named {
            name: String,
        }
        let v = Self::last_json(&self.run(&["snapshots"], Duration::from_secs(20)).await?)?;
        let named: Vec<Named> = serde_json::from_value(v["named"].clone())?;
        Ok(named.into_iter().map(|n| n.name).collect())
    }

    /// Resets a trial sandbox's lifetime to the longest. Only from here: the sandbox's own key
    /// can't extend it.
    pub async fn extend_trial(&self, id: &str) -> Result<()> {
        let ttl = TRIAL_TTL_SECS.to_string();
        self.run(&["extend", id, "--ttl", &ttl], Duration::from_secs(20)).await.map(drop)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        self.run(&["delete", id, "--yes"], Duration::from_secs(120))
            .await
            .map(drop)
    }

    /// Exposes `port` (bound to loopback on the sandbox) on a stable public HTTPS URL.
    pub async fn host_public(&self, id: &str, port: u16) -> Result<String> {
        self.host(id, port, "--public", true).await
    }

    /// Exposes `port` on a stable HTTPS URL that only opens with the token it carries.
    /// `loopback`: the service listens on loopback only, so Boat relays to it. Wrong for a
    /// service on every address: the relay would hold its port.
    pub async fn host_private(&self, id: &str, port: u16, loopback: bool) -> Result<String> {
        self.host(id, port, "--private", loopback).await
    }

    async fn host(&self, id: &str, port: u16, access: &str, loopback: bool) -> Result<String> {
        let port = port.to_string();
        let mut args = vec!["host", id, &port, access];
        args.extend(loopback.then_some("--localhost"));
        let v = Self::last_json(&self.run(&args, Duration::from_secs(60)).await?)?;
        v["url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("boat host returned no url"))
    }

    pub async fn exec(&self, id: &str, script: &str, timeout_secs: u64) -> Result<ExecResult> {
        let t = timeout_secs.to_string();
        // The CLI exits with the command's code; its JSON result is what matters.
        // T3BOAT_NO_MISE keeps the image's tools on PATH: t3boat's scripts run the image's
        // `node`, not one the user picked with mise (see provision.sh).
        let (_, stdout, stderr) = self
            .output(
                &["exec", id, "--timeout", &t, "--", "env", "T3BOAT_NO_MISE=1", "bash", "-lc", script],
                Duration::from_secs(timeout_secs + 60),
            )
            .await?;
        match Self::last_json(&stdout) {
            Ok(v) => Ok(serde_json::from_value(v)?),
            Err(_) => bail!("boat exec failed: {}", stderr.trim()),
        }
    }

    /// Runs `script` and fails unless it exits 0. Returns stdout.
    pub async fn exec_ok(&self, id: &str, script: &str, timeout_secs: u64) -> Result<String> {
        let r = self.exec(id, script, timeout_secs).await?;
        if r.exit_code != Some(0) {
            let detail = if r.stderr.trim().is_empty() { r.stdout.trim() } else { r.stderr.trim() };
            bail!("command on the machine failed ({:?}): {detail}", r.exit_code);
        }
        Ok(r.stdout)
    }

    pub async fn usage_since(&self, id: &str, since_unix: i64) -> Result<Usage> {
        let since = since_unix.to_string();
        let v = Self::last_json(
            &self.run(&["usage", id, "--since", &since], Duration::from_secs(20)).await?,
        )?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn starts(&self) -> Result<Starts> {
        let v = Self::last_json(&self.run(&["limits", "--all"], Duration::from_secs(20)).await?)?;
        let day = &v["starts"]["day"];
        Ok(Starts {
            used_today: day["used"].as_u64().unwrap_or(0),
            limit_today: day["limit"].as_u64().unwrap_or(0),
        })
    }

    /// Starts a browser sign-in, or picks up the one already pending. Without a terminal the
    /// CLI opens no browser, so the caller opens the page.
    pub async fn start_sign_in(&self) -> Result<SignIn> {
        let v = Self::last_json(&self.run(&["onboard"], Duration::from_secs(60)).await?)?;
        let url = v["url"].as_str().ok_or_else(|| anyhow!("boat onboard gave no sign-in page: {v}"))?;
        Ok(SignIn { url: url.to_owned(), code: v["userCode"].as_str().map(str::to_owned) })
    }

    /// Waits until the started sign-in completes or expires.
    pub async fn finish_sign_in(&self) -> Result<()> {
        self.run(&["onboard", "--wait"], Duration::from_secs(900)).await.map(drop)
    }

    /// Copies a local file to `remote_path` on the sandbox.
    pub async fn upload(&self, id: &str, local: &Path, remote_path: &str) -> Result<()> {
        let to = format!("{id}:{remote_path}");
        self.run(&["scp", path_str(local)?, &to], Duration::from_secs(1800)).await.map(drop)
    }

    /// Forwards `local` on this computer to `remote` in the sandbox, for as long as the returned
    /// tunnel lives.
    pub async fn forward(&self, id: &str, remote: u16, local: u16) -> Result<Tunnel> {
        // Else another listener on the port would pass the readiness check below.
        if std::net::TcpListener::bind(("127.0.0.1", local)).is_err() {
            bail!("port {local} is in use on this computer");
        }
        let (port, remote) = (local, remote.to_string());
        let p = port.to_string();
        let mut tunnel = Tunnel::spawn(&self.bin, &["forward", id, "--remote", &remote, "--local", &p])
            .context("running boat forward")?;
        for _ in 0..100 {
            if let Some(status) = tunnel.child.try_wait()? {
                bail!("boat forward exited ({status}); is port {port} free on this computer?");
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return Ok(tunnel);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("boat forward did not open port {port}")
    }
}

/// A running `boat forward`. It ends when this is dropped, and when this app dies.
pub struct Tunnel {
    child: tokio::process::Child,
    _stdin: Option<tokio::process::ChildStdin>,
}

impl Tunnel {
    /// `boat forward` runs `ssh` and does not stop it when it is itself killed, so a kill of
    /// the CLI alone leaves the port taken. A shell holds both in one process group and ends
    /// the group when its stdin closes: on drop, and on any death of this app.
    #[cfg(unix)]
    fn spawn(bin: &Path, args: &[&str]) -> std::io::Result<Self> {
        let mut cmd = command("sh");
        cmd.args(["-c", r#"{ "$@"; kill 0; } & read _; kill 0"#, "sh"])
            .arg(bin)
            .args(args)
            .env("BOAT_NO_UPDATE", "1")
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        Ok(Self { child, _stdin: stdin })
    }

    #[cfg(not(unix))]
    fn spawn(bin: &Path, args: &[&str]) -> std::io::Result<Self> {
        let mut cmd = command(bin);
        cmd.args(args)
            .env("BOAT_NO_UPDATE", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        Ok(Self { child: cmd.spawn()?, _stdin: None })
    }

    /// Returns once the tunnel has ended by itself.
    pub async fn ended(&mut self) {
        let _ = self.child.wait().await;
    }
}

/// What a failed command said: its stderr, else its stdout.
fn said<'a>(stdout: &'a str, stderr: &'a str) -> &'a str {
    if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() }
}

/// Command-line form of a path; the Boat CLI and git only take UTF-8 here.
pub(crate) fn path_str(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| anyhow!("path is not UTF-8: {}", path.display()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::{Boat, Resume, Sandbox, Tunnel};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    }

    #[tokio::test]
    async fn a_dropped_tunnel_takes_the_ssh_of_its_cli_with_it() {
        let dir = std::env::temp_dir().join(format!("t3boat-tunnel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cli, pidfile) = (dir.join("boat"), dir.join("pid"));
        // Like the CLI: starts a child and leaves it running when it is killed.
        std::fs::write(&cli, "#!/bin/sh\nsleep 300 &\necho $! > \"$1\"\nwait\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();

        let tunnel = Tunnel::spawn(&cli, &[pidfile.to_str().unwrap()]).unwrap();
        let mut pid = String::new();
        for _ in 0..100 {
            pid = std::fs::read_to_string(&pidfile).unwrap_or_default().trim().to_owned();
            if !pid.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(alive(&pid), "the child of the CLI runs while the tunnel is held");

        drop(tunnel);
        for _ in 0..100 {
            if !alive(&pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alive(&pid), "the child of the CLI ends with the tunnel");
    }

    const TRIAL_BOAT: &str = r#"#!/bin/sh
d=$(dirname "$0"); shift
echo "$*" >> "$d/log"
case " $* " in
  *" --no-auto-stop "*) [ -f "$d/trial" ] || [ -f "$d/down" ] || { echo '{"id":"bx_new"}'; exit 0; }
    [ -f "$d/down" ] && { echo 'Boat is down' >&2; exit 1; }
    echo '{"code":"trial_auto_stop_required","error":"Set a TTL of 2 hours or less"}' >&2; exit 1 ;;
  *" --ttl 7200 "*) echo '{"id":"bx_new"}' ;;
  *) exit 1 ;;
esac
"#;

    fn fake_boat(name: &str, flag: Option<&str>) -> (Boat, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("t3boat-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("boat");
        std::fs::write(&bin, TRIAL_BOAT).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        if let Some(flag) = flag {
            std::fs::write(dir.join(flag), "").unwrap();
        }
        (Boat::at(bin), dir)
    }

    fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    #[tokio::test]
    async fn trial_accounts_get_the_longest_ttl_instead_of_no_auto_stop() {
        let (boat, dir) = fake_boat("trial", Some("trial"));
        assert_eq!(boat.create("m", "default", None).await.unwrap(), "bx_new");
        assert_eq!(boat.resume("bx_new", "small").await.unwrap(), Resume::Resumed);
        assert_eq!(
            calls(&dir),
            [
                "new --name m --type default --no-auto-stop",
                "new --name m --type default --ttl 7200",
                "resume bx_new --type small --no-auto-stop",
                "resume bx_new --type small --ttl 7200",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn paid_accounts_and_other_failures_never_fall_back_to_a_ttl() {
        let (paid, dir) = fake_boat("paid", None);
        assert_eq!(paid.create("m", "large", None).await.unwrap(), "bx_new");
        assert_eq!(calls(&dir), ["new --name m --type large --no-auto-stop"]);
        let _ = std::fs::remove_dir_all(&dir);

        let (down, dir) = fake_boat("down", Some("down"));
        let err = down.create("m", "default", None).await.unwrap_err().to_string();
        assert!(err.contains("Boat is down"), "{err}");
        assert_eq!(calls(&dir), ["new --name m --type default --no-auto-stop"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_trial_lifetime_this_app_sets_is_renewed() {
        let ends = "2026-11-24T12:00:00Z".parse().unwrap();
        let sandbox = |ttl_seconds| Sandbox {
            id: "bx_1".into(),
            state: "running".into(),
            size: None,
            stopped_at: None,
            archive_after: Some(ends),
            ttl_seconds,
        };
        assert_eq!(sandbox(Some(7200)).trial_deadline(), Some(ends));
        assert_eq!(sandbox(None).trial_deadline(), None);
        assert_eq!(sandbox(Some(3600)).trial_deadline(), None);
    }
}
