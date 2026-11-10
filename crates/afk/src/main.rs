#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
mod gui;
use rapidbot_afk::{Account, Result};
use std::io::{self, BufRead, IsTerminal, Read};

fn main() {
    #[cfg(windows)]
    if std::env::args_os().len() == 1 {
        gui::run();
        return;
    }
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(cli());
}
async fn cli() {
    if let Err(error) = entry().await {
        eprintln!("AFK error: {error}");
        std::process::exit(1);
    }
}
async fn entry() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "rapidbot-afk <host[:port]> --token-stdin [--accept-code-of-conduct]\nMinecraft {} (protocol {}). Reads one Minecraft Services access token line from redirected stdin. Ctrl+C disconnects.\nNo world, physics, AI, game ticks, automatic reconnect or token storage.",
            rapidbot_protocol::VERSION_NAME,
            rapidbot_protocol::PROTOCOL_VERSION
        );
        return Ok(());
    }
    let server = &args[0];
    let mut token_stdin = false;
    let mut accept = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "--token-stdin" => token_stdin = true,
            "--accept-code-of-conduct" => accept = true,
            _ => return Err(format!("unknown option: {arg}").into()),
        }
    }
    if !token_stdin || io::stdin().is_terminal() {
        return Err(
            "use --token-stdin with redirected input to avoid echoing a token into the terminal"
                .into(),
        );
    }
    let mut token = String::new();
    io::stdin().lock().take(16385).read_line(&mut token)?;
    if token.len() > 16384 {
        return Err("token input exceeds limit".into());
    }
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err("empty Minecraft access token".into());
    }
    tokio::select! {
        result=async {
            let account=rapidbot_auth::account_from_access_token(token).await?;
            eprintln!("Authenticated profile: {}",account.name);
            rapidbot_afk::run(server,&Account::Online(account),accept).await
        }=>result,
        result=tokio::signal::ctrl_c()=>{result?;eprintln!("AFK disconnected.");Ok(())}
    }
}
