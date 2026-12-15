fn main() -> std::process::ExitCode {
    match comb::cli::run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("comb: {err:#}");
            std::process::ExitCode::from(1)
        }
    }
}
