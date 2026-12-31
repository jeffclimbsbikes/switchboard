mod driver;

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => driver::session(),
        Some("usage") => driver::usage(),
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(_) => {
            claude_driver::event::log("usage: switchboard-claude [usage | --version]");
            ExitCode::from(2)
        }
    }
}
