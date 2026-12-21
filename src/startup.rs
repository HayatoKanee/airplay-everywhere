//! User-session startup keeps the receiver on the desktop audio device.
//! Installing registers this exact executable. No elevation or file copying.
use std::env;
use std::fs::{self, File};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Action {
    /// Register this executable for the current user's next login.
    Install,
    /// Show login registration and whether this user's receiver is running.
    Status,
    /// Ask the current user's running receiver to exit.
    Stop,
    /// Remove the login entry. Leave the current session alone.
    Uninstall,
}

pub(crate) fn directory() -> Result<PathBuf> {
    Ok(env::home_dir()
        .context("Cannot locate user home")?
        .join(".airplay-everywhere"))
}

// Both AirPlay profiles must announce the same public speaker ID, including
// after a restart or a DHCP change. Never publish a physical adapter address.
fn load_speaker_id(path: &std::path::Path) -> Result<[u8; 6]> {
    use std::io::Write;
    match fs::read_to_string(path) {
        Ok(value) => {
            let value = value.trim();
            ensure!(
                value.len() == 12 && value.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid speaker ID"
            );
            let raw = u64::from_str_radix(value, 16)?.to_be_bytes();
            let id: [u8; 6] = raw[2..].try_into()?;
            ensure!(
                id[0] & 3 == 2,
                "Expected a locally administered unicast speaker ID"
            );
            Ok(id)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // The per-user instance lock serializes first use.
            let mut id = [0u8; 6];
            getrandom::fill(&mut id)
                .map_err(|e| anyhow::anyhow!("Generating speaker ID failed: {e}"))?;
            id[0] = (id[0] & 0xfc) | 2;
            let value = id.map(|b| format!("{b:02X}")).concat();
            let mut file = File::create_new(path)?;
            writeln!(file, "{value}")?;
            Ok(id)
        }
        Err(e) => Err(e.into()),
    }
}

pub struct Instance {
    _lock: File,
    stop: PathBuf,
    status: PathBuf,
}

impl Instance {
    pub fn acquire() -> Result<Self> {
        let dir = directory()?;
        fs::create_dir_all(&dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("receiver.lock"))?;
        lock.try_lock()
            .context("Cannot lock receiver. Is it already running?")?;
        let stop = dir.join("stop");
        if stop.try_exists()? {
            fs::remove_file(&stop)?;
        }
        let instance = Self {
            _lock: lock,
            stop,
            status: dir.join("status"),
        };
        instance.report("Starting");
        Ok(instance)
    }

    pub fn speaker_id(&self) -> Result<[u8; 6]> {
        let path = self.status.with_file_name("speaker-id");
        load_speaker_id(&path).with_context(|| format!("Reading speaker ID at {}", path.display()))
    }

    pub fn report(&self, message: &str) {
        if let Err(err) = fs::write(&self.status, message) {
            eprintln!("Could not save receiver status: {err}");
        }
    }

    pub fn stopping(&self) -> bool {
        self.stop.exists()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.status);
        let _ = fs::remove_file(&self.stop);
    }
}

fn running() -> Result<bool> {
    let path = directory()?.join("receiver.lock");
    if !path.try_exists()? {
        return Ok(false);
    }
    let file = File::options().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub fn manage(action: Action, args: &[String]) -> Result<()> {
    match action {
        Action::Status => {
            let active = running()?;
            println!("Receiver running: {active}");
            if active && let Ok(message) = fs::read_to_string(directory()?.join("status")) {
                println!("{message}");
            }
            println!("Registered for login: {}", platform::registered()?);
        }
        Action::Install => {
            ensure!(
                !platform::registered()?,
                "Already registered. Uninstall before changing login settings"
            );
            let exe = env::current_exe()?;
            let exe = exe.to_str().context("Executable path must be UTF-8")?;
            ensure!(
                !exe.chars().any(char::is_control),
                "Invalid executable path"
            );
            platform::install(exe, args)?;
            println!("Registered {exe} for next login. Keep this file in place.");
        }
        Action::Uninstall => {
            if platform::registered()? {
                platform::uninstall()?;
            }
            println!("Login startup removed. Use stop to end the current session.");
        }
        Action::Stop => {
            if running()? {
                let path = directory()?.join("stop");
                if !path.try_exists()? {
                    File::create_new(path)?;
                }
                println!("Stop requested.");
            } else {
                println!("Receiver is not running.");
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_registry::CURRENT_USER;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "AirPlay Everywhere";

    pub fn registered() -> Result<bool> {
        match CURRENT_USER.open(RUN).and_then(|key| key.get_string(NAME)) {
            Ok(cmd) => {
                ensure!(
                    cmd.contains(r#""--at-login""#),
                    "Unrecognized login entry. Leaving it untouched"
                );
                Ok(true)
            }
            Err(e) if e.code().0 == 0x80070002u32 as i32 => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn install(exe: &str, args: &[String]) -> Result<()> {
        let mut command = format!(r#""{exe}""#);
        for arg in args {
            ensure!(
                !arg.contains('"') && !arg.ends_with('\\'),
                "A Windows login name cannot contain quotes or end in a backslash"
            );
            command.push_str(&format!(r#" "{arg}""#));
        }
        ensure!(
            command.encode_utf16().count() < 260,
            "Login command too long. Move the executable to a shorter path"
        );
        CURRENT_USER.create(RUN)?.set_string(NAME, command)?;
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        CURRENT_USER
            .options()
            .write()
            .open(RUN)?
            .remove_value(NAME)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::process::Command;

    const UNIT: &str = "airplay-everywhere.service";

    fn path() -> Result<PathBuf> {
        let config = match env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
            Some(path) if path.is_absolute() => path,
            _ => env::home_dir()
                .context("No home directory")?
                .join(".config"),
        };
        Ok(config.join("systemd/user").join(UNIT))
    }

    pub fn registered() -> Result<bool> {
        managed_file(&path()?, "Description=AirPlay Everywhere")
    }

    fn systemctl(action: &str) -> Result<()> {
        let status = Command::new("systemctl")
            .args(["--user", action, UNIT])
            .status()?;
        ensure!(status.success(), "systemctl --user {action} failed");
        Ok(())
    }

    pub fn install(exe: &str, args: &[String]) -> Result<()> {
        let unit = path()?;
        let data = super::systemd_unit(exe, args);
        super::write_new(&unit, &data)?;
        if let Err(err) = systemctl("enable") {
            fs::remove_file(unit)?;
            return Err(err);
        }
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        systemctl("disable")?;
        fs::remove_file(path()?)?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    fn path() -> Result<PathBuf> {
        Ok(env::home_dir()
            .context("No home directory")?
            .join("Library/LaunchAgents/io.github.airplay-everywhere.plist"))
    }

    pub fn registered() -> Result<bool> {
        managed_file(&path()?, "<string>io.github.airplay-everywhere</string>")
    }

    pub fn install(exe: &str, args: &[String]) -> Result<()> {
        super::write_new(&path()?, &super::launch_agent(exe, args))
    }

    pub fn uninstall() -> Result<()> {
        fs::remove_file(path()?)?;
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn managed_file(path: &std::path::Path, marker: &str) -> Result<bool> {
    if !path.try_exists()? {
        return Ok(false);
    }
    ensure!(
        fs::read_to_string(path)?.contains(marker),
        "Unrecognized login file. Leaving it untouched"
    );
    Ok(true)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write_new(path: &std::path::Path, data: &str) -> Result<()> {
    use std::io::Write;
    fs::create_dir_all(path.parent().context("Missing startup directory")?)?;
    File::create_new(path)?.write_all(data.as_bytes())?;
    Ok(())
}

#[cfg(any(test, target_os = "linux"))]
fn systemd_unit(exe: &str, args: &[String]) -> String {
    // ':' disables systemd variable expansion. Specifiers still need %%.
    let words = std::iter::once(exe)
        .chain(args.iter().map(String::as_str))
        .map(|s| {
            format!(
                "\"{}\"",
                s.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "[Unit]\nDescription=AirPlay Everywhere\n\n[Service]\nExecStart=:{words}\nRestart=on-failure\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n"
    )
}

#[cfg(any(test, target_os = "macos"))]
fn launch_agent(exe: &str, args: &[String]) -> String {
    let words = std::iter::once(exe)
        .chain(args.iter().map(String::as_str))
        .map(|s| {
            format!(
                "<string>{}</string>",
                s.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            )
        })
        .collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>io.github.airplay-everywhere</string>
<key>ProgramArguments</key><array>{words}</array>
<key>RunAtLoad</key><true/>
</dict></plist>"#
    )
}

#[test]
fn startup_entries_keep_literal_names() {
    let args = ["--name=Den & <Hall> 100% $USER".to_string()];
    assert!(
        systemd_unit("/a b/play", &args)
            .contains(r#":"/a b/play" "--name=Den & <Hall> 100%% $USER""#)
    );
    assert!(
        launch_agent("/a b/play", &args)
            .contains("<string>--name=Den &amp; &lt;Hall&gt; 100% $USER</string>")
    );
}

#[test]
fn speaker_identity_persists_without_silently_replacing_damaged_data() {
    let dir = std::env::temp_dir().join(format!(
        "airplay-identity-{}-{}",
        std::process::id(),
        getrandom::u64().unwrap()
    ));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("speaker-id");
    let first = load_speaker_id(&path).unwrap();
    assert_eq!(first[0] & 3, 2);
    assert_eq!(load_speaker_id(&path).unwrap(), first);
    for invalid in ["", "1234", "00abcdefghij", "FFFFFFFFFFFF"] {
        fs::write(&path, invalid).unwrap();
        assert!(load_speaker_id(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
