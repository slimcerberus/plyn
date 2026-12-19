use super::origin::{Origin, Scheme};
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
    // HTTPS to a private address still requires TLS trust — anonymous local access is HTTP only.
    if origin.scheme() != Scheme::Http {
        return false;
    }
    match origin.host().parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_unique_local() || ip.is_loopback(),
        Err(_) => origin.host().ends_with(".local") && origin.host().len() > 6,
    }
}

fn candidate_paths_for(
    steerable: bool,
    id: &str,
    session_paths: Vec<PathBuf>,
    runtime_path: PathBuf,
    app_path: PathBuf,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    if steerable {
        push_unique(runtime_path.clone());
    }
    for path in session_paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with("auth.json") {
            continue;
        }
        // Skip the legacy stable-only app-dir entry so debug and stable installs never share.
        if path.parent() == Some(std::path::Path::new(plx_base::paths::LEGACY_APP_DIR)) {
            continue;
        }
        let replaced = name.replace("auth.json", "local-server.json");
        let candidate = path.with_file_name(replaced);
        if candidate == app_path {
            push_unique(PathBuf::from(format!("/media/developer/temp/{id}-local-server.json")));
        }
        push_unique(candidate);
    }
    push_unique(PathBuf::from(format!("/media/developer/{id}-local-server.json")));
    push_unique(PathBuf::from(format!("/media/internal/.{id}-local-server.json")));
    push_unique(PathBuf::from(format!("/media/developer/temp/{id}-local-server.json")));
    push_unique(app_path);
    if !steerable {
        push_unique(runtime_path);
    }
    out
}

fn candidate_paths() -> Vec<PathBuf> {
    candidate_paths_for(
        plx_base::paths::ENV_STEERABLE,
        plx_base::paths::app_id(),
        plx_base::paths::session_candidates(),
        plx_base::paths::in_runtime_dir("local-server.json"),
        plx_base::paths::in_app_dir("local-server.json"),
    )
}

fn is_ephemeral_runtime_path(path: &PathBuf) -> bool {
    !plx_base::paths::ENV_STEERABLE
        && *path == plx_base::paths::in_runtime_dir("local-server.json")
}

fn local_config_server(config: LocalServerConfig) -> Result<ServerRef, String> {
    if config.version != 1
        || config.name.chars().count() > 80
        || config.name.len() > 320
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

fn load_from_paths(paths: &[PathBuf]) -> Result<Option<ServerRef>, String> {
    use std::io::Read;

    for path in paths {
        let (mut file, _) = match open_owned_regular(path) {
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

fn load_from_session() -> Option<ServerRef> {
    let value = super::session::load_local_server_from_session()?;
    let config: LocalServerConfig = serde_json::from_value(value).ok()?;
    local_config_server(config).ok()
}

pub fn load_local_server_config() -> Result<Option<ServerRef>, String> {
    let paths = candidate_paths();
    let (ephemeral, durable): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(is_ephemeral_runtime_path);
    if let Some(server) = load_from_paths(&durable)? {
        return Ok(Some(server));
    }
    if let Some(server) = load_from_session() {
        return Ok(Some(server));
    }
    load_from_paths(&ephemeral)
}

fn save_to_paths(paths: &[PathBuf], bytes: &[u8]) -> Result<(), String> {
    let mut last_error = String::from("no writable candidate path");
    for winner in paths {
        match write_atomic(winner, bytes) {
            Ok(()) => {
                for stale in paths.iter().filter(|path| *path != winner) {
                    let _ = std::fs::remove_file(stale);
                }
                return Ok(());
            }
            Err(error) => {
                last_error = format!("could not save local server configuration: {error:?}");
            }
        }
    }
    Err(last_error)
}

pub fn save_local_server_config(server: &ServerRef) -> Result<(), String> {
    let origin = server.origin();
    if !server.token.is_empty() || !anonymous_local_origin(&origin) {
        return Err("anonymous server must use a tokenless local origin".into());
    }
    let config = LocalServerConfig {
        version: 1,
        origin: origin.base(),
        name: server.name.clone(),
        machine_id: server.machine_id.clone(),
    };
    let bytes = serde_json::to_vec(&config)
        .map_err(|_| "could not encode local server configuration".to_owned())?;
    parse_local_server_config(&bytes)?;

    let file_result = save_to_paths(&candidate_paths(), &bytes);
    let session_saved = serde_json::to_value(&config)
        .ok()
        .is_some_and(super::session::save_local_server_in_session);

    if file_result.is_ok() || session_saved {
        Ok(())
    } else {
        file_result
    }
}

#[cfg(test)]
mod local_server_config_tests {
    use super::*;
    use crate::plex::session::{Session, TempSession};

    #[test]
    fn anonymous_local_origins_accept_private_addresses_and_mdns_names_only() {
        for value in [
            "http://192.168.1.25:32400",
            "http://10.0.0.10:32400",
            "http://172.16.4.2:32400",
            "http://127.0.0.1:32400",
            "http://plexbox.local:32400",
        ] {
            let origin = Origin::parse(value).unwrap();
            assert!(anonymous_local_origin(&origin), "{value}");
        }
        for value in [
            "https://192.168.1.25:32400",
            "http://203.0.113.10:32400",
            "http://plex.example.com:32400",
            "http://.local:32400",
        ] {
            let origin = Origin::parse(value).unwrap();
            assert!(!anonymous_local_origin(&origin), "{value}");
        }
    }

    #[test]
    fn local_server_config_round_trips_and_rejects_non_local_or_oversized() {
        let bytes = serde_json::to_vec(&LocalServerConfig {
            version: 1,
            origin: "http://192.168.1.25:32400".into(),
            name: "Living Room’s Plex".into(),
            machine_id: "server-1".into(),
        })
        .unwrap();
        let restored = parse_local_server_config(&bytes).unwrap();
        assert_eq!(restored.origin_url, "http://192.168.1.25:32400");
        assert_eq!(restored.address, "192.168.1.25");
        assert_eq!(restored.port, 32400);
        assert_eq!(restored.machine_id, "server-1");
        assert!(restored.token.is_empty());
        assert!(parse_local_server_config(
            br#"{"version":1,"origin":"http://203.0.113.10:32400","name":"Remote","machineId":"s1"}"#
        )
        .is_err());
        assert!(parse_local_server_config(
            br#"{"version":2,"origin":"http://192.168.1.25:32400","name":"LAN","machineId":"s1"}"#
        )
        .is_err());
        assert!(parse_local_server_config(&vec![b'x'; 4097]).is_err());
    }

    #[test]
    fn candidate_paths_preserve_install_id_and_fall_back_to_next_writable_path() {
        let paths = candidate_paths_for(
            false,
            "com.beb.plxnative.debug",
            vec![
                PathBuf::from("/media/developer/com.beb.plxnative.debug-auth.json"),
                PathBuf::from("/media/internal/.com.beb.plxnative.debug-auth.json"),
                PathBuf::from("/app/pkg/auth.json"),
                PathBuf::from("/tmp/com.beb.plxnative.debug/auth.json"),
            ],
            PathBuf::from("/tmp/com.beb.plxnative.debug/local-server.json"),
            PathBuf::from("/app/pkg/local-server.json"),
        );
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/media/developer/com.beb.plxnative.debug-local-server.json"),
                PathBuf::from("/media/internal/.com.beb.plxnative.debug-local-server.json"),
                PathBuf::from("/media/developer/temp/com.beb.plxnative.debug-local-server.json"),
                PathBuf::from("/app/pkg/local-server.json"),
                PathBuf::from("/tmp/com.beb.plxnative.debug/local-server.json"),
            ]
        );

        let dir = std::env::temp_dir().join(format!("plxnative-local-server-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let missing_dir_path = dir.join("readonly-missing").join("local-server.json");
        let writable_path = dir.join("writable-local-server.json");
        let stale_path = dir.join("stale-local-server.json");
        std::fs::write(&stale_path, br#"{"version":1,"origin":"http://192.168.1.9:32400","name":"Old","machineId":"old"}"#).unwrap();

        let bytes = br#"{"version":1,"origin":"http://192.168.1.25:32400","name":"Living Room","machineId":"s1"}"#;
        save_to_paths(&[missing_dir_path.clone(), writable_path.clone(), stale_path.clone()], bytes).unwrap();
        assert!(!stale_path.exists());
        let restored = load_from_paths(&[missing_dir_path, writable_path]).unwrap().unwrap();
        assert_eq!(restored.origin_url, "http://192.168.1.25:32400");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_server_config_persists_inside_session_when_files_cannot_write() {
        let _guard = plx_base::testlock::serial();
        let _temp = TempSession::new("local-server-session-persist");
        crate::plex::session::save(&Session {
            client_id: "cid-local".into(),
            ..Default::default()
        });
        let config = LocalServerConfig {
            version: 1,
            origin: "http://192.168.1.25:32400".into(),
            name: "Living Room".into(),
            machine_id: "server-1".into(),
        };
        assert!(crate::plex::session::save_local_server_in_session(
            serde_json::to_value(&config).unwrap()
        ));
        let restored = load_from_session().expect("session carries saved local server");
        assert_eq!(restored.origin_url, "http://192.168.1.25:32400");
        assert_eq!(restored.machine_id, "server-1");
        assert!(restored.token.is_empty());
    }
}
