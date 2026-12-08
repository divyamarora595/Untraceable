#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().any(|a| a == "--fetch-gemma4") {
        let rt = tokio::runtime::Runtime::new().expect("failed to build tokio runtime");
        let res = rt.block_on(async {
            let client = untraceable::inference::LocalInferenceClient::new()
                .map_err(|e| e.to_string())?;
            let cfg = untraceable::inference::InferenceConfig::default();
            client
                .bootstrap_gemma4(&cfg)
                .await
                .map_err(|e| e.to_string())
        });
        match res {
            Ok(status) => {
                println!(
                    "Gemma 4 cached & ready: {} ({:?})",
                    status.model_id, status.local_source
                );
                return;
            }
            Err(err) => {
                eprintln!("Failed to fetch Gemma 4: {err}");
                std::process::exit(1);
            }
        }
    }

    untraceable::run();
}
