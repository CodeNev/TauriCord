//! `tauricord-proxy` — standalone TCPR proxy server binary.
//!
//! Usage:
//!   tauricord-proxy [--config config.toml]
//!   tauricord-proxy --generate-secret

use std::path::PathBuf;
use std::time::Duration;

use tauricord_proxy_server::{Config, ProxyServer};

fn print_help() {
    println!(
        "tauricord-proxy {}\n\n\
         USAGE:\n    tauricord-proxy [--config <path>]\n    tauricord-proxy --generate-secret\n\n\
         OPTIONS:\n    --config <path>      Configuration file (default: config.toml)\n    \
         --generate-secret    Print a fresh random secret and exit\n    \
         --version            Print version and exit\n    --help               Print this help and exit",
        env!("CARGO_PKG_VERSION")
    );
}

fn generate_secret() -> String {
    // 32 random bytes from the OS, hex-encoded. Reading /dev/urandom
    // on Unix and using the system RNG via std on Windows would need
    // platform code; instead derive from time + pid + address space
    // layout is NOT acceptable for a secret, so use getrandom through
    // the `rand` OS source re-exported by snow's resolver stack is
    // also unavailable. Use a tiny self-contained OS read.
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut buf = [0u8; 32];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(&mut buf).is_ok() {
                return buf.iter().map(|b| format!("{b:02x}")).collect();
            }
        }
    }
    #[cfg(windows)]
    {
        // BCryptGenRandom via raw FFI to avoid an extra dependency.
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                algorithm: *mut std::ffi::c_void,
                buffer: *mut u8,
                length: u32,
                flags: u32,
            ) -> i32;
        }
        let mut buf = [0u8; 32];
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                0x0000_0002,
            )
        };
        if status == 0 {
            return buf.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    eprintln!("error: could not read randomness from the operating system");
    std::process::exit(1);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_path = PathBuf::from("config.toml");
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print_help();
                return;
            }
            "--version" | "-V" => {
                println!("tauricord-proxy {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--generate-secret" => {
                println!("{}", generate_secret());
                return;
            }
            "--config" | "-c" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --config needs a path");
                    std::process::exit(2);
                }
                config_path = PathBuf::from(&args[i]);
            }
            other => {
                eprintln!("error: unknown argument {other} (try --help)");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let config = match Config::from_file(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            eprintln!(
                "hint: copy config.example.toml to {} and set a real secret \
                 (tauricord-proxy --generate-secret)",
                config_path.display()
            );
            std::process::exit(1);
        }
    };

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(&config.logging.level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let server = ProxyServer::new(config);
    let stats = server.stats();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await;
        loop {
            interval.tick().await;
            tracing::info!(
                active_clients = stats
                    .active_clients
                    .load(std::sync::atomic::Ordering::Relaxed),
                total_clients = stats
                    .total_clients
                    .load(std::sync::atomic::Ordering::Relaxed),
                rejected = stats
                    .rejected_clients
                    .load(std::sync::atomic::Ordering::Relaxed),
                tcp_streams = stats.tcp_streams.load(std::sync::atomic::Ordering::Relaxed),
                udp_datagrams = stats
                    .udp_datagrams
                    .load(std::sync::atomic::Ordering::Relaxed),
                "health"
            );
        }
    });

    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    if let Err(e) = server.run(shutdown).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
