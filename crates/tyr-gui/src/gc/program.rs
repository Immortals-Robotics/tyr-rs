//! The game controller's own program: getting it from the league, and running it on this machine.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use io::udp;

use super::HERE;
use crate::tyr::{Process, STOPPED};

const RELEASES: &str = "https://github.com/RoboCup-SSL/ssl-game-controller/releases";
const NAME: &str = "ssl-game-controller_";
const PART: &str = "download.part";
/// How often a download is asked whether it is done.
const ASK: Duration = Duration::from_millis(50);

/// Where it is kept, and beside it what it writes itself. `None` where the system has no place for it.
pub fn home() -> Option<PathBuf> {
    Some(eframe::storage_dir(crate::NAME)?.join("game-controller"))
}

/// A program that was downloaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub path: PathBuf,
    /// As the league names it: `v3.17.0`.
    pub version: String,
}

/// The one in `home`, if any. There is only one, but for the moment after a newer one came.
pub fn installed(home: &Path) -> Option<Installed> {
    let entries = std::fs::read_dir(home).ok()?;
    let programs = entries.flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let version = name.strip_prefix(NAME)?.strip_suffix(std::env::consts::EXE_SUFFIX)?.to_string();
        let changed = entry.metadata().ok()?.modified().ok();
        Some((changed, Installed { path: entry.path(), version }))
    });
    programs.max_by_key(|(changed, _)| *changed).map(|(_, installed)| installed)
}

/// How much of a download is there.
pub fn loaded(home: &Path) -> u64 {
    std::fs::metadata(home.join(PART)).map_or(0, |data| data.len())
}

/// Gets the newest one into `home`, unless it is there. It ends soon after `stop` is set.
pub fn download(home: &Path, stop: &AtomicBool) -> Result<Installed, String> {
    download_from(RELEASES, home, stop)
}

fn download_from(releases: &str, home: &Path, stop: &AtomicBool) -> Result<Installed, String> {
    std::fs::create_dir_all(home).map_err(|error| format!("Cannot make {}: {error}", home.display()))?;
    let log = home.join("download.txt");
    // It answers with where the newest one is.
    let latest = format!("{releases}/latest");
    let arguments = ["-w", "%{redirect_url}", "-o", if cfg!(windows) { "NUL" } else { "/dev/null" }];
    let answer = curl(&arguments, &latest, &log, stop)?;
    let version = answer.trim().rsplit_once("/tag/").map(|(_, tag)| tag).filter(|tag| is_version(tag));
    let version = version.ok_or_else(|| format!("{latest} does not say which one is the newest."))?;
    if let Some(installed) = installed(home).filter(|installed| installed.version == version) {
        return Ok(installed);
    }
    let asset = asset(version, std::env::consts::OS, std::env::consts::ARCH)?;
    let part = home.join(PART);
    let url = format!("{releases}/download/{version}/{asset}");
    curl(&["-L", "-o", &part.to_string_lossy()], &url, &log, stop)?;
    let path = home.join(format!("{NAME}{version}{}", std::env::consts::EXE_SUFFIX));
    let cannot = |error: std::io::Error| format!("Cannot keep {}: {error}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755)).map_err(cannot)?;
    }
    let old = installed(home);
    std::fs::rename(&part, &path).map_err(cannot)?;
    if let Some(old) = old {
        // Windows does not let go of one that runs. Then it stays, and the newer one is taken.
        let _ = std::fs::remove_file(old.path);
    }
    let _ = std::fs::remove_file(&log);
    Ok(Installed { path, version: version.to_string() })
}

/// It becomes part of a file's name and of an address.
fn is_version(tag: &str) -> bool {
    let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    tag.starts_with(|c: char| c.is_ascii_alphanumeric()) && tag.chars().all(is_part)
}

/// The name of the file for this machine.
fn asset(version: &str, os: &str, arch: &str) -> Result<String, String> {
    let system = match os {
        "macos" => "darwin",
        "linux" | "windows" => os,
        _ => return Err(format!("The league has no program for {os}.")),
    };
    let machine = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "arm",
        _ => return Err(format!("The league has no program for {arch}.")),
    };
    let end = if os == "windows" { ".exe" } else { "" };
    Ok(format!("{NAME}{version}_{system}_{machine}{end}"))
}

/// Runs `curl`, which every system that we run on has, and returns what it printed. Its own
/// connections know the proxies and the certificates of the machine.
fn curl(arguments: &[&str], url: &str, log: &Path, stop: &AtomicBool) -> Result<String, String> {
    let mut command = Command::new("curl");
    // No time for the whole, as nobody knows how fast the network is, but one for standing still.
    command.args(["-sSf", "--proto-redir", "=https", "--connect-timeout", "15"]);
    command.args(["--speed-limit", "1", "--speed-time", "30"]).args(arguments).arg(url);
    let mut child = Process::start(command, log)?;
    let status = loop {
        match child.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if stop.load(Ordering::Relaxed) => return Err(STOPPED.into()),
            Ok(None) => std::thread::sleep(ASK),
            Err(error) => return Err(format!("Lost curl: {error}")),
        }
    };
    let said = std::fs::read_to_string(log).unwrap_or_default();
    if status.success() { Ok(said) } else { Err(format!("Cannot download {url}: {}", said.trim())) }
}

/// Where a game controller that is started here listens and sends.
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    /// Where the stack listens to vision and to the referee.
    pub vision: String,
    pub referee: String,
    /// Nobody else on the network hears it.
    pub alone: bool,
}

/// Starts `program` with what it writes in `home`, so that it goes on with the match of the last time.
/// The [`Relay`] has to live as long as it.
pub fn command(program: &Path, home: &Path, network: &Network) -> Result<(Command, Option<Relay>), String> {
    let dir = home.join("run");
    std::fs::create_dir_all(&dir).map_err(|error| format!("Cannot make {}: {error}", dir.display()))?;
    let relay = if network.alone { Some(Relay::start(&network.referee)?) } else { None };
    let mut command = Command::new(program);
    command.current_dir(dir).args(arguments(network, relay.as_ref().map(|relay| relay.addr)));
    Ok((command, relay))
}

fn arguments(network: &Network, relay: Option<SocketAddrV4>) -> Vec<String> {
    let page = format!("{HERE}:{}", io::gc::PORT);
    let mut arguments = vec!["-address".into(), page, "-visionAddress".into(), network.vision.clone()];
    let mut add = |name: &str, value: String| arguments.extend([name.to_string(), value]);
    match relay {
        None => add("-publishAddress", network.referee.clone()),
        Some(relay) => {
            add("-publishAddress", relay.to_string());
            // Otherwise anybody on the network can connect as a team or an autoref.
            for (name, port) in
                [("autoref", 10007), ("team", 10008), ("ci", 10009), ("remoteControl", io::rcon::PORT)]
            {
                add(&format!("-{name}Address"), format!("{HERE}:{port}"));
            }
        }
    }
    arguments
}

/// Sends on what the game controller says to its multicast group, but only on this machine.
///
/// It sends to the group on every network that the machine has, and it has no switch for that. Its setting
/// for one network picks a source address, and whether that also keeps the datagrams there depends on the
/// system. So it is told to send to us.
pub struct Relay {
    addr: SocketAddrV4,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Relay {
    fn start(to: &str) -> Result<Self, String> {
        let to: SocketAddrV4 = to.parse().map_err(|_| format!("{to} is no address to send to."))?;
        let timeout = base::Duration::from_millis(100);
        let bind = || udp::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), timeout);
        let sockets = bind().and_then(|input| Ok((input, bind()?)));
        let cannot = |error: io::net::Error| format!("Cannot pass on what the referee says: {error}");
        let (input, output) = sockets.map_err(cannot)?;
        udp::set_multicast_interface(&output, Ipv4Addr::LOCALHOST).map_err(cannot)?;
        let port = input.local_addr().map_err(|error| error.to_string())?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let work = move || {
            let mut buffer = vec![0; udp::MAX_DATAGRAM];
            while !stopped.load(Ordering::Relaxed) {
                // It sends one from each address of the machine.
                if let Ok(Some((len, from))) = udp::recv(&input, &mut buffer)
                    && from.ip().is_loopback()
                {
                    // The next one says the same.
                    let _ = output.send_to(&buffer[..len], to);
                }
            }
        };
        let thread = std::thread::Builder::new().name("referee relay".into()).spawn(work);
        let thread = Some(thread.map_err(|error| error.to_string())?);
        Ok(Self { addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port), stop, thread })
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // It looks every tenth of a second.
            let _ = thread.join();
        }
    }
}

/// Shows the page `url`, one of ours, in the browser.
pub fn browse(url: &str) -> Result<(), String> {
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(opener);
    command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|error| format!("Cannot open a browser: {error}"))?;
    // Unix keeps what is left of a program until somebody asks how it ended.
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, UdpSocket};

    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn the_file_for_each_machine_is_named_as_the_league_does() {
        let name = |os, arch| asset("v3.17.0", os, arch);
        assert_eq!(name("macos", "aarch64").unwrap(), "ssl-game-controller_v3.17.0_darwin_arm64");
        assert_eq!(name("windows", "x86_64").unwrap(), "ssl-game-controller_v3.17.0_windows_amd64.exe");
        assert!(name("linux", "riscv64").is_err() && name("haiku", "x86_64").is_err());
        for bad in ["", "..", "v1/../..", "v 1", "-o"] {
            assert!(!is_version(bad), "{bad}");
        }
    }

    /// Answers each request with the next of `answers`, and returns what was asked for.
    fn server(answers: Vec<String>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let thread = std::thread::spawn(move || {
            let answer = |answer: String| {
                let mut stream = listener.accept().unwrap().0;
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut bytes = [0; 4096];
                let len = stream.read(&mut bytes).unwrap();
                stream.write_all(answer.as_bytes()).unwrap();
                String::from_utf8_lossy(&bytes[..len]).split(' ').nth(1).unwrap_or_default().to_string()
            };
            answers.into_iter().map(answer).collect()
        });
        (url, thread)
    }

    fn newest(version: &str) -> String {
        let to = format!("https://example.invalid/releases/tag/{version}");
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn file(text: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
    }

    #[test]
    fn a_newer_program_takes_the_place_of_the_old_one() {
        let dir = TempDir::new("gc");
        let go = AtomicBool::new(false);
        assert_eq!(installed(dir.path()), None);
        let missing = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        let answers =
            vec![newest("v1"), file("one"), newest("v1"), newest("v2"), missing, newest("v2"), file("two")];
        let (url, thread) = server(answers);
        let first = download_from(&url, dir.path(), &go).unwrap();
        assert_eq!((first.version.as_str(), std::fs::read(&first.path).unwrap()), ("v1", b"one".to_vec()));
        assert_eq!(download_from(&url, dir.path(), &go).unwrap(), first);
        assert!(download_from(&url, dir.path(), &go).unwrap_err().contains("404"));
        assert_eq!(installed(dir.path()), Some(first.clone()), "the old one stays when there is no new one");
        let second = download_from(&url, dir.path(), &go).unwrap();
        assert_eq!((installed(dir.path()), first.path.exists()), (Some(second), false));
        let asked = thread.join().unwrap();
        assert_eq!(asked.len(), 7);
        assert!(asked[0] == "/latest" && asked[1].starts_with("/download/v1/ssl-game-controller_v1_"));
    }

    #[test]
    fn it_stays_on_this_machine_only_if_told_so() {
        let network =
            Network { vision: "224.5.23.2:10006".into(), referee: "224.5.23.1:10003".into(), alone: false };
        assert_eq!(
            arguments(&network, None).join(" "),
            "-address 127.0.0.1:8081 -visionAddress 224.5.23.2:10006 -publishAddress 224.5.23.1:10003"
        );
        let alone = arguments(&network, Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7))).join(" ");
        assert!(alone.contains("-publishAddress 127.0.0.1:7 ") && !alone.contains("224.5.23.1"));
        assert!(alone.ends_with("-remoteControlAddress 127.0.0.1:10011"));
    }

    #[test]
    fn what_the_referee_says_is_passed_on() {
        let stack = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        stack.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let relay = Relay::start(&stack.local_addr().unwrap().to_string()).unwrap();
        let referee = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        referee.send_to(b"halt", relay.addr).unwrap();
        let mut buffer = [0; 16];
        let len = stack.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..len], b"halt");
        assert!(Relay::start("nowhere").is_err());
    }
}
