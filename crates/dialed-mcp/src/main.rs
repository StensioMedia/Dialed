//! Local, read-only view of the saved Dialed configuration.
use dialed_config::Config;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;

#[derive(Clone)]
struct SettingsServer {
    file: PathBuf,
    tool_router: ToolRouter<Self>,
}

async fn read_settings(path: &Path) -> Result<String, String> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let (source, settings) = match tokio::fs::File::open(path).await {
        Ok(file) => {
            let mut text = String::new();
            file.take(MAX_BYTES + 1)
                .read_to_string(&mut text)
                .await
                .map_err(|_| "Could not read the saved configuration as UTF-8.")?;
            if text.len() as u64 > MAX_BYTES {
                return Err("Configuration exceeds 1 MiB.".into());
            }
            (
                "file",
                Config::parse(&text).map_err(|_| "Invalid Dialed configuration.")?,
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ("defaults", Config::default())
        }
        Err(_) => return Err("Could not open the saved configuration.".into()),
    };
    Ok(serde_json::json!({"source": source, "settings": settings}).to_string())
}

#[tool_router]
impl SettingsServer {
    #[tool(
        description = "Read saved knob modes, last saved mode, scroll speed, double-press window, overlay and last saved lighting. Values are from the config file, not live readings from a keyboard.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_settings(&self) -> Result<String, String> {
        read_settings(&self.file).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for SettingsServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("dialed-mcp", env!("CARGO_PKG_VERSION")))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = Config::default_path().ok_or("APPDATA is missing")?;
    let server = SettingsServer {
        file: path,
        tool_router: SettingsServer::tool_router(),
    };
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
