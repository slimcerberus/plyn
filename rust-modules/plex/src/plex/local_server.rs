use super::origin::Origin;
use super::probe::Location;
use super::session::{open_owned_regular, write_atomic, ServerRef};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalServerConfig {
    version: u32,
    origin: String,
    name: String,
    #[serde(rename = "machineId")]
    machine_id: String,
}

/// Whether an origin is explicitly local enough for credential-free access.
pub fn anonymous_local_origin(origin: &Origin) -> bool {
    match origin.host().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_unique_local() || ip.is_loopback(),
        Err(_) => origin.host().ends_with(".local") && origin.host().len() > 6,
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in plx_base::paths::session_candidates() {
        let candidate = path.with_file_name("local-server.json");
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    let runtime = plx_base::paths::in_runtime_dir("local-server.json");
    if !out.contains(&runtime) {
        out.push(runtime);
    }
    out
}

fn local_config_server(config: LocalServerConfig) -> Result<ServerRef, String> {
    if config.version != 1
        || config.name.len() > 80
        || config.machine_id.len() > 128
        || !config
            .machine_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("unsupported local server configuration".into());
    }
    let origin =
        Origin::parse(&config.origin).ok_or_else(|| "invalid local server origin".to_owned())?;
    if !anonymous_local_origin(&origin) {
        return Err("anonymous server must use a local origin".into());
    }
    Ok(ServerRef {
        name: config.name,
        machine_id: config.machine_id,
        address: origin.host().to_owned(),
        port: i64::from(origin.port()),
        origin_url: origin.base(),
        tier: Some(Location::Local),
        ..Default::default()
    })
}

pub fn parse_local_server_config(bytes: &[u8]) -> Result<ServerRef, String> {
    if bytes.len() > 4096 {
        return Err("local server configuration exceeds 4096 bytes".into());
    }
    let config: LocalServerConfig = serde_json::from_slice(bytes)
        .map_err(|_| "invalid local server configuration".to_owned())?;
    local_config_server(config)
}

pub fn load_local_server_config() -> Result<Option<ServerRef>, String> {
    use std::io::Read;

    for path in candidate_paths() {
        let (mut file, _) = match open_owned_regular(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => continue,
        };
        let mut bytes = Vec::new();
        if file.by_ref().take(4097).read_to_end(&mut bytes).is_err() {
            return Err("could not read local server configuration".into());
        }
        return parse_local_server_config(&bytes).map(Some);
    }
    Ok(None)
}

pub fn save_local_server_config(server: &ServerRef) -> Result<(), String> {
    let origin = server.origin();
    if !server.token.is_empty() || !anonymous_local_origin(&origin) {
        return Err("anonymous server must use a tokenless local origin".into());
    }
    let bytes = serde_json::to_vec(&LocalServerConfig {
        version: 1,
        origin: origin.base(),
        name: server.name.clone(),
        machine_id: server.machine_id.clone(),
    })
    .map_err(|_| "could not encode local server configuration".to_owned())?;
    parse_local_server_config(&bytes)?;

    let mut last_error = String::from("no writable candidate path");
    for path in candidate_paths() {
        match write_atomic(&path, &bytes) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = format!("could not save local server configuration: {error:?}");
            }
        }
    }
    Err(last_error)
}
