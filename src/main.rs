use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let command = std::env::args().nth(1);
    if hanabotti::place::is_foreign_agent() {
        // The hooks of the user run this program for every session, and that agent has hooks of its own.
        if command.as_deref() == Some("hook") {
            return ExitCode::SUCCESS;
        }
        eprintln!(
            "hanabotti: this agent belongs to the hanabotti for trying things out. Use the full path of its command"
        );
        return ExitCode::FAILURE;
    }
    let result = match command.as_deref() {
        Some("serve") => hanabotti::serve::run().await,
        Some("hook") => {
            hanabotti::hook::run(hanabotti::serve::now_ms());
            Ok(())
        }
        Some("agent") if std::env::args().nth(2).as_deref() == Some("launch") => {
            match hanabotti::resume::launch(&std::env::args().skip(3).collect::<Vec<_>>()) {
                Ok(code) => return code,
                Err(error) => Err(error),
            }
        }
        Some("agent") => match hanabotti::agent::run(&std::env::args().nth(2).unwrap_or_default()).await {
            Ok(code) => return code,
            Err(error) => Err(error),
        },
        Some("stage") => hanabotti::stage::run(&std::env::args().skip(2).collect::<Vec<_>>()).await,
        Some("trial") => hanabotti::trial::run(&std::env::args().skip(2).collect::<Vec<_>>()).await,
        Some(_) => hanabotti::cli::run(&std::env::args().skip(1).collect::<Vec<_>>()).await,
        None => {
            eprintln!("{}\n  hanabotti <serve|hook|agent>", hanabotti::cli::USAGE);
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hanabotti: {error:#}");
            ExitCode::FAILURE
        }
    }
}
