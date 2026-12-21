#![forbid(unsafe_code)]

mod audio;
mod diagnostics;
#[cfg(airplay_timed)]
mod multiroom;
#[cfg(airplay_timed)]
#[path = "../native/src/playout.rs"]
mod playout;
mod startup;
mod volume;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use shairplay::{AirPlayMode, Ap1Encryption, BindConfig, MdnsScope, RaopServer};
use tokio::time::sleep;

use audio::{Handler, Output, Speaker};

/// Play AirPlay audio through the default speakers on a trusted LAN.
#[derive(Parser, Debug)]
#[command(version)]
struct Options {
    #[arg(value_enum, conflicts_with_all = ["list", "check"])]
    action: Option<startup::Action>,
    /// Wait for the LAN and sound device at login.
    #[arg(long)]
    retry: bool,
    #[cfg(windows)]
    #[arg(long, hide = true)]
    at_login: bool,
    /// Speaker name in the AirPlay picker (defaults to the computer name).
    #[arg(long, value_parser = room_name)]
    name: Option<String>,
    /// Local IPv4 address. Required if several private addresses are active.
    #[arg(long)]
    bind: Option<Ipv4Addr>,
    /// Follow one adapter by its --list name, including after DHCP changes.
    #[arg(long, conflicts_with = "bind", value_parser = adapter_name)]
    interface: Option<String>,
    /// Advertise classic AirPlay instead of experimental AirPlay 2 audio.
    #[arg(long)]
    classic: bool,
    /// Use PTP-scheduled AirPlay 2 audio (experimental).
    #[cfg(airplay_timed)]
    #[arg(long, conflicts_with = "classic")]
    multiroom: bool,
    /// List eligible local IPv4 addresses and exit.
    #[arg(long, conflicts_with = "check")]
    list: bool,
    /// Check address selection and silent audio callbacks without advertising.
    #[arg(long)]
    check: bool,
}

fn adapter_name(s: &str) -> Result<String, String> {
    if s.trim().is_empty() || s.chars().any(char::is_control) {
        return Err("use an adapter name from --list".to_owned());
    }
    Ok(s.to_owned())
}

fn room_name(s: &str) -> Result<String, String> {
    // The classic DNS-SD label also has a 12-digit address and '@'.
    let s = s.trim();
    if s.is_empty() || s.len() > 50 || s.chars().any(char::is_control) {
        return Err("choose a name with 1–50 UTF-8 bytes and no control characters".into());
    }
    Ok(s.to_owned())
}

fn default_name() -> String {
    let host = gethostname::gethostname();
    room_name(host.to_string_lossy().split('.').next().unwrap_or_default())
        .unwrap_or_else(|_| "AirPlay Everywhere".to_owned())
}

fn interfaces() -> Result<Vec<(Ipv4Addr, String)>> {
    let mut result = Vec::new();
    for interface in if_addrs::get_if_addrs()? {
        if let IpAddr::V4(ip) = interface.ip()
            && interface.is_oper_up()
            && !interface.is_p2p()
            && ip.is_private()
        {
            result.push((ip, interface.name));
        }
    }
    Ok(result)
}

fn select(interfaces: &[(Ipv4Addr, String)], requested: Option<Ipv4Addr>) -> Result<Ipv4Addr> {
    match (requested, interfaces) {
        (Some(ip), _) if interfaces.iter().any(|(addr, _)| *addr == ip) => Ok(ip),
        (Some(ip), _) => bail!("{ip} is unavailable. Use --list to check local addresses"),
        (_, [(ip, _)]) => Ok(*ip),
        (_, []) => bail!("No active private IPv4 LAN address"),
        _ => bail!("Multiple LAN addresses. Run --list, then use --bind <IPv4>"),
    }
}

fn receiver(
    name: &str,
    ip: Ipv4Addr,
    classic: bool,
    speaker: Arc<Speaker>,
    id: [u8; 6],
) -> Result<RaopServer> {
    let bind = BindConfig::new().addrs([IpAddr::V4(ip)]);
    let bind = if classic { bind } else { bind.port(7000) };
    let builder = RaopServer::builder().name(name).hwaddr(id);
    let builder = if classic {
        builder
            .mode(AirPlayMode::AirPlay1)
            .advertise_encryption(vec![Ap1Encryption::None, Ap1Encryption::Rsa])
    } else {
        builder.mode(AirPlayMode::AirPlay2)
    };
    Ok(builder
        .mdns_scope(MdnsScope::from_bind(&bind))
        .bind(bind)
        .output_max_channels(2)
        .output_sample_rate(speaker.rate)
        .build(Arc::new(Handler(speaker)))?)
}

async fn open_output() -> Result<Output> {
    let output = Output::open()?;
    for _ in 0..30 {
        sleep(Duration::from_millis(100)).await;
        if !output.healthy() {
            break;
        }
        if output.callbacks() >= 2 {
            return Ok(output);
        }
    }
    bail!("Default output did not start delivering audio callbacks")
}

async fn monitor(
    output: &Output,
    ip: Ipv4Addr,
    options: &Options,
    instance: &startup::Instance,
    ready: &str,
) -> Result<()> {
    let mut callbacks = output.callbacks();
    let mut last = String::new();
    loop {
        #[cfg(airplay_timed)]
        if options.multiroom {
            for _ in 0..8 {
                sleep(Duration::from_millis(250)).await;
                ensure!(output.speaker.group.healthy(), "PTP listener stopped");
                output.calibrate();
            }
        } else {
            sleep(Duration::from_secs(2)).await;
        }
        #[cfg(not(airplay_timed))]
        sleep(Duration::from_secs(2)).await;
        #[cfg(airplay_timed)]
        output.save_volume();
        let status = format!("{ready}\n{}{}", output.progress(), diagnostics::recent());
        if last != status {
            instance.report(&status);
            last = status;
        }
        let current = output.callbacks();
        ensure!(
            output.healthy() && callbacks != current,
            "Audio device stopped"
        );
        callbacks = current;
        ensure!(options.address()? == ip, "LAN address changed");
        let lost = output.take_dropped();
        if lost != 0 {
            eprintln!("Audio queue full, dropped {lost} frames");
        }
    }
}

impl Options {
    fn address(&self) -> Result<Ipv4Addr> {
        let mut available = interfaces()?;
        if let Some(name) = &self.interface {
            available.retain(|(_, adapter)| adapter == name);
            ensure!(!available.is_empty(), "No private IPv4 address on {name}");
        }
        select(&available, self.bind)
    }

    fn login_args(&self) -> Vec<String> {
        let mut args = vec!["--retry".to_owned()];
        #[cfg(windows)]
        args.push("--at-login".into());
        if self.classic {
            args.push("--classic".into());
        }
        #[cfg(airplay_timed)]
        if self.multiroom {
            args.push("--multiroom".into());
        }
        if let Some(ip) = self.bind {
            args.push(format!("--bind={ip}"));
        }
        if let Some(name) = &self.interface {
            args.push(format!("--interface={name}"));
        }
        if let Some(name) = &self.name {
            args.push(format!("--name={name}"));
        }
        args
    }
}

async fn shutdown(instance: &startup::Instance) -> Result<()> {
    let stop = async {
        while !instance.stopping() {
            sleep(Duration::from_millis(500)).await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        let _ = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
            .recv()
            .await;
        Ok::<_, std::io::Error>(())
    };
    #[cfg(windows)]
    let terminate = std::future::pending::<std::io::Result<()>>();
    tokio::select! {
        signal = tokio::signal::ctrl_c() => signal?,
        signal = terminate => signal?,
        _ = stop => (),
    }
    Ok(())
}

async fn connect(
    options: &Options,
    name: &str,
    id: [u8; 6],
) -> Result<(RaopServer, Output, Ipv4Addr)> {
    let ip = options.address()?;
    let output = open_output().await?;
    #[cfg(airplay_timed)]
    let mut output = output;
    let mut server = receiver(name, ip, options.classic, output.speaker.clone(), id)?;
    #[cfg(airplay_timed)]
    if options.multiroom {
        output.remember_volume(startup::directory()?.join("volume-db"));
        output
            .speaker
            .group
            .start(ip, &server.service_info().raop_name)
            .await?;
        output.calibrate();
    }
    if let Err(error) = server.start().await {
        server.stop().await;
        return Err(error).context("Starting AirPlay");
    }
    if server.mdns_scope_applied().is_none() {
        eprintln!("Discovery disabled by CI environment");
    }
    Ok((server, output, ip))
}

async fn run(options: &Options, name: &str) -> Result<()> {
    let instance = startup::Instance::acquire()?;
    let id = instance.speaker_id()?;
    tracing::subscriber::set_global_default(diagnostics::ProtocolLog)?;
    let exit = shutdown(&instance);
    tokio::pin!(exit);
    let mut retry = options.retry;
    loop {
        let failure = match connect(options, name, id).await {
            Ok((mut server, output, ip)) => {
                retry = true;
                let profile = if options.classic {
                    "Classic"
                } else {
                    #[cfg(airplay_timed)]
                    if options.multiroom {
                        "AirPlay 2 PTP preview"
                    } else {
                        "AirPlay 2 preview"
                    }
                    #[cfg(not(airplay_timed))]
                    "AirPlay 2 preview"
                };
                let ready = format!(
                    "{name} ({profile}) listening on {ip}:{}",
                    server.service_info().port
                );
                instance.report(&ready);
                eprintln!("{ready}. Press Ctrl+C to stop.");
                let result = tokio::select! {
                    signal = &mut exit => {
                        server.stop().await;
                        return signal;
                    }
                    result = monitor(&output, ip, options, &instance, &ready) => result,
                };
                server.stop().await;
                result
            }
            Err(error) if retry => Err(error),
            Err(error) => return Err(error),
        };
        if let Err(error) = failure {
            instance.report(&format!("Waiting to reconnect: {error:#}"));
            eprintln!("{error:#}. Retrying in 5 seconds.");
        }
        tokio::select! {
            signal = &mut exit => return signal,
            _ = sleep(Duration::from_secs(5)) => (),
        }
    }
}

// Decoding and PTP are independent. CPAL owns its own playback thread.
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let options = Options::parse();
    if let Some(action) = options.action {
        return startup::manage(action, &options.login_args());
    }
    #[cfg(windows)]
    if options.at_login {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        // Start in the interactive user's audio session without leaving a console open.
        Command::new(std::env::current_exe()?)
            .args(
                options
                    .login_args()
                    .into_iter()
                    .filter(|arg| arg != "--at-login"),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .spawn()?;
        return Ok(());
    }
    if options.list {
        for (ip, name) in interfaces()? {
            println!("{ip}\t{name}");
        }
        return Ok(());
    }
    let name = options.name.clone().unwrap_or_else(default_name);
    if options.check {
        let ip = options.address()?;
        eprintln!("Speaker: {name} on {ip}");
        let output = open_output().await?;
        eprintln!(
            "OK: {} silent callbacks. Network services were not started.",
            output.callbacks()
        );
        return Ok(());
    }
    run(&options, &name).await
}

#[cfg(test)]
mod tests;
