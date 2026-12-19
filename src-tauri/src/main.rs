fn main() {
    #[cfg(feature = "core")]
    {
        if let Some(exit) = handy_lib::cli::run(std::env::args_os().skip(1)) {
            std::process::exit(exit);
        }
        let mut arguments = std::env::args_os().skip(1);
        if arguments.next().is_some_and(|arg| arg == "mcp") {
            let connection = match arguments.next() {
                Some(option) if option == "--connection" => {
                    arguments.next().map(std::path::PathBuf::from)
                }
                None => handy_lib::ipc::data_directory()
                    .ok()
                    .map(|path| path.join("ipc/connection.json")),
                _ => None,
            };
            let Some(connection) = connection.filter(|_| arguments.next().is_none()) else {
                eprintln!("Usage: handy mcp [--connection /absolute/path/to/connection.json]");
                std::process::exit(2);
            };
            let runtime =
                tokio::runtime::Runtime::new().expect("Could not initialize MCP forwarding");
            if let Err(error) = runtime.block_on(handy_lib::ipc::bridge(connection)) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(feature = "desktop")]
    if let Err(error) = fix_path_env::fix() {
        eprintln!("Could not load the user's shell PATH: {error}");
    }
    handy_lib::run();
}
