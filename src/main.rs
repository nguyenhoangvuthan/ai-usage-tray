use ai_usage_tray::{bridge, install, paths::Paths, providers::Collector};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
#[derive(Parser)]
#[command(version, about = "Theo dõi usage Claude Code, Codex và Gemini · Rust")]
struct Args {
    #[arg(long)]
    once: bool,
    #[arg(long)]
    show: bool,
    #[arg(long)]
    settings: bool,
    /// Chỉ đọc log/bridge cục bộ, không gọi mạng hoặc CLI.
    #[arg(long)]
    offline: bool,
    #[arg(long)]
    screenshot: Option<PathBuf>,
    #[arg(long)]
    quit_after: Option<f64>,
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Subcommand)]
enum Action {
    /// Cài binary, statusLine bridge và autostart/systemd user service.
    Install {
        #[arg(long)]
        service: bool,
        #[arg(long)]
        start: bool,
        #[arg(long)]
        dry_run: bool,
    },
    Uninstall {
        #[arg(long)]
        dry_run: bool,
    },
    /// Nhận JSON statusLine trên stdin, chỉ lưu quota.
    Bridge,
}
fn capture(paths: &Paths) {
    let value = serde_json::from_reader(std::io::stdin().lock());
    let result = value
        .ok()
        .and_then(|v| bridge::capture(&v, &paths.state).ok())
        .unwrap_or_else(|| "AI Usage Tray · đang chờ dữ liệu".into());
    println!("{result}");
}
fn run() -> Result<()> {
    let paths = Paths::from_env()?;
    if std::env::args_os()
        .next()
        .and_then(|p| {
            PathBuf::from(p)
                .file_name()
                .map(|s| s == "ai-usage-claude-bridge")
        })
        .unwrap_or(false)
    {
        capture(&paths);
        return Ok(());
    }
    let args = Args::parse();
    match args.command {
        Some(Action::Install {
            service,
            start,
            dry_run,
        }) => install::install(&paths, service, start, dry_run),
        Some(Action::Uninstall { dry_run }) => install::uninstall(&paths, dry_run),
        Some(Action::Bridge) => {
            capture(&paths);
            Ok(())
        }
        None if args.once => {
            let result = Collector::new(paths, !args.offline)?.scan();
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        None => {
            #[cfg(feature = "gui")]
            {
                ai_usage_tray::gui::run(
                    paths,
                    args.show,
                    args.settings,
                    args.offline,
                    args.screenshot,
                    args.quit_after,
                )
            }
            #[cfg(not(feature = "gui"))]
            {
                anyhow::bail!("Bản build không có GUI. Dùng --once hoặc build với feature gui.")
            }
        }
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("AI Usage Tray: {e}");
        std::process::exit(1);
    }
}
