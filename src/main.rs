//! `hyper_tunerd` 進入點：依 argv 決定啟動 daemon 或 CLI。
//!
//! `service.sh` 使用 `hyper_tunerd --daemon`；一般使用者則直接跑子指令。
//! 兩者共用同一個 binary（契約 §3.1）。

use std::sync::Arc;

use hyper_tunerd::cli;
use hyper_tunerd::daemon::{Daemon, DaemonOptions};
use hyper_tunerd::ipc::Response;
use hyper_tunerd::log::Level;
use hyper_tunerd::service::ctl::{PropRunner, SystemProps};
use hyper_tunerd::util::fs_abstraction::{Fs, RealFs};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if cli::is_daemon_invocation(&args) {
        std::process::exit(run_daemon(&args));
    }
    std::process::exit(cli::run(args));
}

fn run_daemon(args: &[String]) -> i32 {
    let (dry_run, level_text) = cli::daemon_flags(args);
    let level = Level::parse(&level_text).unwrap_or(Level::Info);
    let fs: Arc<dyn Fs> = Arc::new(RealFs);
    let props: Box<dyn PropRunner> = Box::new(SystemProps);

    let options = DaemonOptions {
        bind_socket: true,
        dry_run,
        log_level: level,
    };
    match Daemon::open(fs, props, options) {
        Ok(mut daemon) => match daemon.run() {
            Ok(()) => 0,
            Err(err) => {
                print_error(&err);
                err.code.exit_code()
            }
        },
        Err(err) => {
            print_error(&err);
            err.code.exit_code()
        }
    }
}

fn print_error(err: &hyper_tunerd::util::Error) {
    match serde_json::to_string(&Response::failure(err)) {
        Ok(text) => println!("{text}"),
        Err(_) => eprintln!("{}", err.message),
    }
}
