use clap::{Args, Parser, Subcommand};

use andrei_os::{config::Config, db, sync};

#[derive(Parser)]
#[command(
    name = "andrei-os",
    about = "AndreiOS: second brain synced from Apple Notes, Reminders and Calendar"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Args, Default)]
struct ServeArgs {
    /// Port on localhost [default: the first free one from 4000]
    #[arg(long, short)]
    port: Option<u16>,
    /// Open the app in the browser
    #[arg(long, short)]
    open: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the web app (default). Also syncs in the background.
    Serve(ServeArgs),
    /// Sync once from Apple Notes, Reminders and Calendar, then exit.
    Sync,
    /// The focus timer's window; the server starts it.
    #[command(hide = true)]
    Widget,
    /// Transcribe Notes audio recordings with Whisper (in-process, Metal).
    Transcribe {
        /// Also those that Whisper has transcribed before.
        #[arg(long)]
        force: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if let Some(Cmd::Widget) = cli.cmd {
        return andrei_os::widget::run(); // before tokio: AppKit needs this very thread
    }
    if cli.cmd.is_none() && opened_as_app() {
        return show();
    }
    tokio::runtime::Runtime::new()?.block_on(run(cli))
}

/// AndreiOS.app was opened from Finder, Spotlight or the Dock: launchd starts
/// it then, under a name of its own. (The background copy gets "serve".)
fn opened_as_app() -> bool {
    std::os::unix::process::parent_id() == 1
        && std::env::var("XPC_SERVICE_NAME")
            .is_ok_and(|n| n.starts_with("application.com.andreios.app."))
}

/// Shows the background copy in the browser, starting it if need be, instead
/// of running a second, invisible one.
fn show() -> anyhow::Result<()> {
    use std::process::Command;
    let uid = Command::new("/usr/bin/id").arg("-u").output()?.stdout;
    let uid = String::from_utf8_lossy(&uid);
    let job = format!("gui/{}/com.andreios.server", uid.trim());
    // does nothing when it runs already
    let _ = Command::new("/bin/launchctl")
        .args(["kickstart", &job])
        .status();
    let at = format!("127.0.0.1:{}", andrei_os::config::DEFAULT_PORT);
    for _ in 0..100 {
        if std::net::TcpStream::connect(&at).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Command::new("/usr/bin/open")
        .arg(format!("http://{at}"))
        .status()?;
    Ok(())
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "andrei_os=info,tower_http=warn".into()),
        )
        // Plain text when stdout is a file (launchd log), colours in a terminal.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let mut cfg = Config::from_env()?;
    cfg.ensure_dirs()?;
    let pool = db::open(&cfg.db_path()).await?;

    match cli.cmd.unwrap_or(Cmd::Serve(cli.serve)) {
        Cmd::Serve(args) => {
            if let Some(port) = args.port {
                cfg.bind = Some(format!("127.0.0.1:{port}"));
            }
            let chats = db::open_chat(&cfg.chat_db_path()).await?;
            andrei_os::web::serve(cfg, pool, chats, args.open).await?
        }
        Cmd::Widget => unreachable!("handled in main"),
        Cmd::Sync => {
            let r = sync::run(&cfg, &pool, &mut Default::default()).await;
            for l in &r.lines {
                println!("{l}");
            }
            for w in &r.warnings {
                println!("warning: {w}");
            }
            for e in &r.errors {
                eprintln!("error: {e}");
            }
            if !r.ok {
                std::process::exit(1);
            }
        }
        Cmd::Transcribe { force } => {
            let r = sync::audio::transcribe(&cfg, &pool, i64::MAX, force).await?;
            println!("{} of {} recordings transcribed", r.transcribed, r.pending);
            for w in &r.warnings {
                println!("warning: {w}");
            }
        }
    }
    Ok(())
}
