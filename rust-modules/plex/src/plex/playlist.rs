//! Server-side playlists built from a season or an entire series.
//!
//! The original app's "play this season / shuffle this season / shuffle the whole
//! series" actions are playlist operations: the episode list is resolved on the
//! server, a playlist is created with that order, and a PlayQueue is opened from the
//! playlist so the player follows the playlist's own "up next" (including the
//! shuffle/repeat the viewer asked for).
//!
//! Two Plex shapes are used:
//!
//! * `POST /playlists` creates the playlist (blank, or seeded with the first key if
//!   the server requires a seed), and `PUT /playlists/{id}/items?uri=…` adds the
//!   remaining keys. The `uri` is the same
//!   `server://{machine}/com.plexapp.plugins.library/library/metadata/{keys}`
//!   form the play queue uses; Plex accepts a comma-separated key list in one value,
//!   so a whole season/series is one add request.
//! * `POST /playQueues?playlistID=…&key=…` opens a queue backed by that playlist.
//!   The queue's first item is returned to the caller, which is what starts playback.

use super::client::{Client, QueryBuilder};
use super::models::Metadata;
use super::servers::client_for;
use super::ServerId;

/// A playlist that was created and a queue opened from it, ready to start.
pub struct PlaylistStart {
    /// The playlist's rating key (`/playlists/{id}`).
    pub playlist_id: String,
    /// The PlayQueue id opened from the playlist (`/playQueues/{id}`).
    pub queue_id: i64,
    /// The queue's first item (the item playback starts on).
    pub first: Metadata,
    /// How many episodes the playlist holds.
    pub count: usize,
}

/// The `server://…/library/metadata/{keys}` URI Plex uses for a playlist item list.
///
/// Plex accepts a comma-separated list of rating keys in this one value, which is
/// what lets a whole season/series be added with a single `PUT`. The caller must
/// percent-encode it as a query value (see [`playlist_path`]); the commas themselves
/// are decoded by the server into separate keys.
pub fn playlist_uri(machine_id: &str, keys: &[String]) -> String {
    format!(
        "server://{machine_id}/com.plexapp.plugins.library/library/metadata/{}",
        keys.join(",")
    )
}

fn put_ok(client: &Client, path: &str) -> bool {
    let status = client.put(path);
    (200..300).contains(&status)
}

/// Create a dumb video playlist containing `keys`, in order.
///
/// The preferred path is a blank playlist followed by one add of the whole key
/// list. If the server rejects the blank create (some builds require a seed), the
/// playlist is created with the first key and the rest are added. Either way the
/// returned id is the playlist rating key.
pub fn create_playlist(client: &Client, name: &str, keys: &[String]) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let machine = client.machine_id();
    let all_uri = playlist_uri(machine, keys);

    let blank = QueryBuilder::new("/playlists")
        .str("type", "video")
        .str("title", name)
        .int("smart", 0)
        .build();
    if let Some(id) = client
        .post_json(&blank)
        .and_then(|c| c.metadata.first().map(|m| m.rating_key.clone()))
    {
        let path = format!(
            "/playlists/{id}/items?uri={}",
            super::client::urlenc_str(&all_uri)
        );
        if put_ok(client, &path) {
            return Some(id);
        }
        return None;
    }

    // Fallback for servers that need a seed: create with the first key, add the rest.
    let first_uri = playlist_uri(machine, &keys[..1]);
    let seeded = QueryBuilder::new("/playlists")
        .str("type", "video")
        .str("title", name)
        .int("smart", 0)
        .str("uri", &first_uri)
        .build();
    let id = client
        .post_json(&seeded)?
        .metadata
        .first()?
        .rating_key
        .clone();
    if keys.len() == 1 {
        return Some(id);
    }
    let rest_uri = playlist_uri(machine, &keys[1..]);
    let path = format!(
        "/playlists/{id}/items?uri={}",
        super::client::urlenc_str(&rest_uri)
    );
    if put_ok(client, &path) {
        Some(id)
    } else {
        None
    }
}

fn queue_first(client: &Client, playlist_id: &str) -> Option<Metadata> {
    let items = client.get_json(&format!("/playlists/{playlist_id}/items"))?;
    let rk = items.metadata.first()?.rating_key.clone();
    if rk.is_empty() {
        return None;
    }
    client
        .get_json(&format!("/library/metadata/{rk}"))?
        .metadata
        .into_iter()
        .next()
}

fn create_queue(
    client: &Client,
    playlist_id: &str,
    first_key: &str,
    shuffle: bool,
    repeat: bool,
) -> Option<(i64, Metadata)> {
    let path = QueryBuilder::new("/playQueues")
        .str("type", "video")
        .str("playlistID", playlist_id)
        .str("key", first_key)
        .int("shuffle", i64::from(shuffle))
        .int("repeat", i64::from(repeat))
        .build();
    let container = client.post_json(&path)?;
    let queue_id = container.play_queue_id;
    if queue_id <= 0 {
        return None;
    }
    let mut metadata = container.metadata;
    let first = if let Some(first) = metadata.first() {
        if !first.rating_key.is_empty() {
            metadata.remove(0)
        } else {
            queue_first(client, playlist_id)?
        }
    } else {
        queue_first(client, playlist_id)?
    };
    Some((queue_id, first))
}

/// Every child of `rating_key` whose `type` is `kind`, across all pages.
///
/// `/library/metadata/{rk}/children` is documented as returning the whole listing
/// for a season's episodes; the loop keeps that true if a server pages the first
/// response, and stops on an empty page or a container that claims nothing left.
fn children_all(client: &Client, rating_key: &str, kind: &str) -> Option<Vec<Metadata>> {
    let mut out = Vec::new();
    let mut start = 0i64;
    loop {
        let page = if start == 0 {
            client.children(rating_key)?
        } else {
            client.children_paged(rating_key, start, 100)?
        };
        let returned = page.metadata.len();
        out.extend(
            page.metadata
                .into_iter()
                .filter(|m| m.kind == kind)
                .collect::<Vec<_>>(),
        );
        if returned == 0 {
            break;
        }
        let total = if page.total_size > 0 {
            page.total_size
        } else {
            returned as i64
        };
        start += returned as i64;
        if start >= total {
            break;
        }
    }
    Some(out)
}

fn season_keys(client: &Client, season_rk: &str) -> Option<Vec<String>> {
    let mut episodes = children_all(client, season_rk, "episode")?;
    episodes.sort_by_key(|e| e.index);
    Some(episodes.into_iter().map(|e| e.rating_key).collect())
}

fn series_keys(client: &Client, show_rk: &str) -> Option<Vec<String>> {
    let seasons = children_all(client, show_rk, "season")?;
    let mut keys = Vec::new();
    let mut ordered_seasons = seasons;
    ordered_seasons.sort_by_key(|s| s.index);
    for season in ordered_seasons {
        let mut episodes = children_all(client, &season.rating_key, "episode")?;
        episodes.sort_by_key(|e| e.index);
        keys.extend(episodes.into_iter().map(|e| e.rating_key));
    }
    Some(keys)
}

/// Deterministic Fisher-Yates, used by tests so the playlist order is assertable.
pub fn shuffle_with_seed<T>(items: &mut [T], seed: u64) {
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    for i in (1..items.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        items.swap(i, j);
    }
}

fn shuffle_keys(keys: &mut [String]) {
    let mut state = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    state ^= state.rotate_left(32) ^ (std::process::id() as u64);
    shuffle_with_seed(keys, state);
}

/// Build a season playlist and open a queue from it.
///
/// `shuffle` randomizes the playlist order; `repeat` asks the queue to loop. The
/// returned `first` is the queue's first item, i.e. what playback starts on.
pub fn build_season_playlist(
    sid: ServerId,
    name: &str,
    season_rk: &str,
    shuffle: bool,
    repeat: bool,
) -> Option<PlaylistStart> {
    let client = client_for(sid)?;
    let mut keys = season_keys(&client, season_rk)?;
    if keys.is_empty() {
        return None;
    }
    if shuffle {
        shuffle_keys(&mut keys);
    }
    let playlist_id = create_playlist(&client, name, &keys)?;
    let (queue_id, first) = create_queue(&client, &playlist_id, &keys[0], shuffle, repeat)?;
    Some(PlaylistStart {
        playlist_id,
        queue_id,
        first,
        count: keys.len(),
    })
}

/// Build a playlist of every episode in every season of a show, and open a queue.
pub fn build_series_playlist(
    sid: ServerId,
    name: &str,
    show_rk: &str,
    shuffle: bool,
    repeat: bool,
) -> Option<PlaylistStart> {
    let client = client_for(sid)?;
    let mut keys = series_keys(&client, show_rk)?;
    if keys.is_empty() {
        return None;
    }
    if shuffle {
        shuffle_keys(&mut keys);
    }
    let playlist_id = create_playlist(&client, name, &keys)?;
    let (queue_id, first) = create_queue(&client, &playlist_id, &keys[0], shuffle, repeat)?;
    Some(PlaylistStart {
        playlist_id,
        queue_id,
        first,
        count: keys.len(),
    })
}

#[cfg(test)]
#[path = "playlist_tests.rs"]
mod playlist_tests;
