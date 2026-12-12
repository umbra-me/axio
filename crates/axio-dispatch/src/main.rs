fn main() -> std::process::ExitCode {
    let result =
        axio_dispatch::cli::run(std::env::args_os().skip(1), &mut std::io::stdout().lock());
    if let Err(error) = result {
        eprintln!("axio-dispatch: {error}");
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}
