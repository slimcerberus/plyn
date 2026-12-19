use super::{build_season_playlist, build_series_playlist, playlist_uri, shuffle_with_seed};
use crate::plex::reset_servers_for_test;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

fn episode(rk: &str, index: u64, show: &str, season: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "episode",
        "ratingKey": rk,
        "index": index,
        "parentRatingKey": season,
        "grandparentRatingKey": show,
        "title": format!("Episode {rk}"),
        "duration": 1_000_000,
    })
}

fn season(rk: &str, index: u64, show: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "season",
        "ratingKey": rk,
        "index": index,
        "parentRatingKey": show,
        "title": format!("Season {index}"),
        "leafCount": 2,
    })
}

fn container(items: &[serde_json::Value]) -> String {
    serde_json::json!({
        "MediaContainer": {
            "size": items.len(),
            "totalSize": items.len(),
            "Metadata": items,
        }
    })
    .to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    BlankCreateWorks,
    SeedRequired,
}

struct Mock {
    requests: Arc<Mutex<Vec<String>>>,
    children: Arc<HashMap<String, Vec<serde_json::Value>>>,
    mode: Mode,
}

impl Mock {
    fn start(children: HashMap<String, Vec<serde_json::Value>>, mode: Mode) -> (Mock, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let port = listener.local_addr().expect("local addr").port();
        let mock = Mock {
            requests: Arc::new(Mutex::new(Vec::new())),
            children: Arc::new(children),
            mode,
        };
        let server = mock.clone_handle();
        thread::spawn(move || server.run(listener));
        (mock, port)
    }

    fn clone_handle(&self) -> MockHandle {
        MockHandle {
            requests: self.requests.clone(),
            children: self.children.clone(),
            mode: self.mode,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests").clone()
    }
}

struct MockHandle {
    requests: Arc<Mutex<Vec<String>>>,
    children: Arc<HashMap<String, Vec<serde_json::Value>>>,
    mode: Mode,
}

impl MockHandle {
    fn run(self, listener: TcpListener) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let requests = self.requests.clone();
            let children = self.children.clone();
            let mode = self.mode;
            thread::spawn(move || {
                let _ = handle_connection(stream, requests, children, mode);
            });
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    requests: Arc<Mutex<Vec<String>>>,
    children: Arc<HashMap<String, Vec<serde_json::Value>>>,
    mode: Mode,
) -> Option<()> {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return None,
    });
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).ok()? == 0 {
            break;
        }
        let mut headers: Vec<String> = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            headers.push(line);
        }
        let content_length = headers
            .iter()
            .find_map(|h| {
                h.to_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; content_length];
        if content_length > 0 && reader.read_exact(&mut body).is_err() {
            break;
        }
        let request = format!("{} {}", request_line.trim(), headers.join(" "));
        requests.lock().expect("requests").push(request);
        let (status, response) = respond(&request_line, &children, mode);
        let out = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{response}",
            response.len()
        );
        if stream.write_all(out.as_bytes()).is_err() {
            break;
        }
    }
    Some(())
}

fn respond(
    request_line: &str,
    children: &HashMap<String, Vec<serde_json::Value>>,
    mode: Mode,
) -> (u16, String) {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let params: HashMap<String, String> = query
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((url_decode(k), url_decode(v)))
        })
        .collect();

    if method == "GET" && path.starts_with("/library/metadata/") && path.ends_with("/children") {
        let rk = path
            .trim_end_matches("/children")
            .strip_prefix("/library/metadata/")
            .unwrap_or("");
        return match children.get(rk) {
            Some(items) => (200, container(items)),
            None => (
                404,
                "{\"MediaContainer\":{\"size\":0,\"Metadata\":[]}}".to_string(),
            ),
        };
    }
    if method == "GET" && path.starts_with("/library/metadata/") {
        let rk = path.strip_prefix("/library/metadata/").unwrap_or("");
        let items = children.get(rk).cloned().unwrap_or_default();
        return (200, container(&items));
    }
    if method == "POST" && path == "/playlists" {
        let seeded = params.contains_key("uri");
        if mode == Mode::SeedRequired && !seeded {
            return (
                400,
                "{\"MediaContainer\":{\"size\":0,\"Metadata\":[]}}".to_string(),
            );
        }
        return (
            200,
            container(&[serde_json::json!({
                "type": "playlist",
                "ratingKey": "p1",
                "title": params.get("title").cloned().unwrap_or_else(|| "Playlist".into()),
            })]),
        );
    }
    if method == "PUT" && path.starts_with("/playlists/") && path.ends_with("/items") {
        return (
            200,
            container(&[serde_json::json!({
                "type": "playlist",
                "ratingKey": "p1",
            })]),
        );
    }
    if method == "POST" && path == "/playQueues" {
        let key = params.get("key").cloned().unwrap_or_default();
        let first = children
            .get(&key)
            .and_then(|items| items.first())
            .cloned()
            .unwrap_or_else(|| episode(&key, 1, "show1", "s1"));
        let queue = serde_json::json!({
            "MediaContainer": {
                "size": 1,
                "playQueueID": 77,
                "playQueueTotalCount": 3,
                "Metadata": [first],
            }
        });
        return (200, queue.to_string());
    }
    (
        404,
        "{\"MediaContainer\":{\"size\":0,\"Metadata\":[]}}".to_string(),
    )
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| match b {
                    b'0'..=b'9' => b - b'0',
                    b'a'..=b'f' => b - b'a' + 10,
                    b'A'..=b'F' => b - b'A' + 10,
                    _ => 0,
                };
                out.push((hex(bytes[i + 1]) << 4) | hex(bytes[i + 2]));
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(request: &str, name: &str) -> Option<String> {
    let target = request.split_whitespace().nth(1)?;
    let (_, query) = target.split_once('?')?;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| url_decode(v))
}

fn register(port: u16, machine: &str) -> crate::plex::ServerId {
    crate::plex::register_for_test(
        machine,
        "127.0.0.1",
        port as i32,
        "test-token",
        "test-client",
    )
}

#[test]
fn playlist_uri_joins_keys() {
    assert_eq!(
        playlist_uri("mach", &["1".into(), "2".into(), "3".into()]),
        "server://mach/com.plexapp.plugins.library/library/metadata/1,2,3"
    );
}

#[test]
fn shuffle_with_seed_is_a_permutation() {
    let mut items: Vec<String> = (0..10).map(|i| i.to_string()).collect();
    let expected = items.clone();
    shuffle_with_seed(&mut items, 42);
    let mut sorted = items.clone();
    sorted.sort();
    assert_eq!(sorted, expected);
    let mut again = expected.clone();
    shuffle_with_seed(&mut again, 42);
    assert_eq!(items, again);
}

#[test]
fn season_playlist_ordered_and_queued() {
    let _serial = plx_base::testlock::serial();
    let mut children = HashMap::new();
    children.insert(
        "s1".into(),
        vec![
            episode("e1", 1, "show1", "s1"),
            episode("e2", 2, "show1", "s1"),
            episode("e3", 3, "show1", "s1"),
        ],
    );
    let (mock, port) = Mock::start(children, Mode::BlankCreateWorks);
    let sid = register(port, "mach-season");
    let start = build_season_playlist(sid, "Show - S1", "s1", false, false)
        .expect("season playlist should build");
    assert_eq!(start.playlist_id, "p1");
    assert_eq!(start.queue_id, 77);
    assert_eq!(start.first.rating_key, "e1");
    assert_eq!(start.count, 3);

    let requests = mock.requests();
    let add = requests
        .iter()
        .find(|r| r.starts_with("PUT /playlists/p1/items?"))
        .expect("add request");
    let uri = query_param(add, "uri").expect("uri param");
    assert_eq!(
        uri,
        "server://mach-season/com.plexapp.plugins.library/library/metadata/e1,e2,e3"
    );
    let queue = requests
        .iter()
        .find(|r| r.starts_with("POST /playQueues?"))
        .expect("queue request");
    assert!(queue.contains("playlistID=p1"));
    assert!(queue.contains("key=e1"));
    assert!(queue.contains("shuffle=0"));
    assert!(queue.contains("repeat=0"));

    reset_servers_for_test();
}

#[test]
fn season_playlist_shuffled_and_repeating() {
    let _serial = plx_base::testlock::serial();
    let mut children = HashMap::new();
    children.insert(
        "s1".into(),
        vec![
            episode("e1", 1, "show1", "s1"),
            episode("e2", 2, "show1", "s1"),
            episode("e3", 3, "show1", "s1"),
        ],
    );
    let (mock, port) = Mock::start(children, Mode::BlankCreateWorks);
    let sid = register(port, "mach-shuffle");
    let start = build_season_playlist(sid, "Show - S1 Shuffled", "s1", true, true)
        .expect("shuffled season playlist should build");
    assert_eq!(start.count, 3);
    assert!(["e1", "e2", "e3"].contains(&start.first.rating_key.as_str()));

    let requests = mock.requests();
    let add = requests
        .iter()
        .find(|r| r.starts_with("PUT /playlists/p1/items?"))
        .expect("add request");
    let uri = query_param(add, "uri").expect("uri param");
    let keys: Vec<&str> = uri
        .rsplit("/metadata/")
        .next()
        .unwrap_or("")
        .split(',')
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec!["e1", "e2", "e3"]);
    let queue = requests
        .iter()
        .find(|r| r.starts_with("POST /playQueues?"))
        .expect("queue request");
    assert!(queue.contains("shuffle=1"));
    assert!(queue.contains("repeat=1"));
    let queue_key = query_param(queue, "key").expect("queue key");
    assert_eq!(queue_key, keys[0]);
    assert_eq!(start.first.rating_key, queue_key);

    reset_servers_for_test();
}

#[test]
fn series_playlist_ordered_across_seasons() {
    let _serial = plx_base::testlock::serial();
    let mut children = HashMap::new();
    children.insert(
        "show1".into(),
        vec![season("s2", 2, "show1"), season("s1", 1, "show1")],
    );
    children.insert(
        "s1".into(),
        vec![
            episode("e1", 1, "show1", "s1"),
            episode("e2", 2, "show1", "s1"),
        ],
    );
    children.insert(
        "s2".into(),
        vec![
            episode("e3", 1, "show1", "s2"),
            episode("e4", 2, "show1", "s2"),
        ],
    );
    let (mock, port) = Mock::start(children, Mode::BlankCreateWorks);
    let sid = register(port, "mach-series");
    let start = build_series_playlist(sid, "Show - All", "show1", false, false)
        .expect("series playlist should build");
    assert_eq!(start.playlist_id, "p1");
    assert_eq!(start.queue_id, 77);
    assert_eq!(start.first.rating_key, "e1");
    assert_eq!(start.count, 4);

    let requests = mock.requests();
    let add = requests
        .iter()
        .find(|r| r.starts_with("PUT /playlists/p1/items?"))
        .expect("add request");
    let uri = query_param(add, "uri").expect("uri param");
    assert_eq!(
        uri,
        "server://mach-series/com.plexapp.plugins.library/library/metadata/e1,e2,e3,e4"
    );

    reset_servers_for_test();
}

#[test]
fn seed_required_server_falls_back_to_seeded_create() {
    let _serial = plx_base::testlock::serial();
    let mut children = HashMap::new();
    children.insert(
        "s1".into(),
        vec![
            episode("e1", 1, "show1", "s1"),
            episode("e2", 2, "show1", "s1"),
            episode("e3", 3, "show1", "s1"),
        ],
    );
    let (mock, port) = Mock::start(children, Mode::SeedRequired);
    let sid = register(port, "mach-seed");
    let start = build_season_playlist(sid, "Show - S1", "s1", false, false)
        .expect("season playlist should build with seeded create");
    assert_eq!(start.playlist_id, "p1");
    assert_eq!(start.first.rating_key, "e1");
    assert_eq!(start.count, 3);

    let requests = mock.requests();
    let adds: Vec<&String> = requests
        .iter()
        .filter(|r| r.starts_with("PUT /playlists/p1/items?"))
        .collect();
    assert_eq!(
        adds.len(),
        1,
        "the seeded create should only add the remaining keys"
    );
    let uri = query_param(adds[0], "uri").expect("uri param");
    assert_eq!(
        uri,
        "server://mach-seed/com.plexapp.plugins.library/library/metadata/e2,e3"
    );

    reset_servers_for_test();
}
