//! **The playlist overlay state** (`OverlayKind::Playlist`): lists every row of the current
//! PlayQueue, highlights the one playing, and lets the viewer jump to any row.
//!
//! The state is owned by [`super::overlay::PlayerOverlayScreen`] as `Panel::Playlist`, like every
//! other player panel. OK on a row asks the app to play it (`PlayerReq::PlayQueueRow`), which
//! `playback::player_requests` resolves through `queue_transport::play`, keeping the playlist's
//! own "up next".

use crate::registry::AppLike;
use plx_plex::plex::QueueRow;
use plx_ui::a11y::{A11y, A11yPath, Role};
use plx_ui::screen::{At, AxisMask, Dir, EdgeRule, ElemKind, Focusable, GroupKind, GroupSpec, Placed, Seat, Step};
use plx_ui::theme;
use plx_ui::{Painter, Rect};
use plx_machine::machine::{Cx, EntryId, FocusKey, GroupId};

/// The playlist overlay's state: the queue's rows and the cursor's row.
#[derive(Clone)]
pub struct PlaylistOverlayState {
    /// Every row of the current PlayQueue.
    pub rows: Vec<QueueRow>,
    /// The cursor's row index (what the viewer has focused).
    pub selected: usize,
    /// The index of the row that is playing now (highlighted).
    pub current: usize,
}

impl PlaylistOverlayState {
    /// Build from the session's queue, seating the cursor on the playing row.
    pub fn new(ps: &plx_media::route::PlaybackSession) -> Self {
        let rows: Vec<QueueRow> = plx_media::route::with_queue(ps, |rows| rows.to_vec());
        let current = plx_media::route::with_queue(ps, |rows| {
            rows.iter()
                .position(|r| {
                    plx_media::route::cur_rk(ps) == r.rk
                        && plx_media::route::cur_sid(ps) == r.sid
                })
                .unwrap_or(0)
        });
        Self { rows, selected: current, current }
    }

    /// Is the queue empty?
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row at `index`, if any.
    pub fn row(&self, index: usize) -> Option<&QueueRow> {
        self.rows.get(index)
    }

    /// The playing row, if any.
    pub fn current_row(&self) -> Option<&QueueRow> {
        self.rows.get(self.current)
    }

    /// Move the cursor by `delta`, clamped to the queue.
    pub fn move_cursor(&mut self, delta: isize) {
        let new = (self.selected as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize;
        self.selected = new;
    }

    /// Label for row `i`: episode kicker + title, or just the title for non-episodes.
    pub fn row_label(&self, i: usize) -> Option<String> {
        let row = self.rows.get(i)?;
        if row.kind == "episode" {
            Some(format!("S{}E{} {}", row.season, row.index, row.title))
        } else {
            Some(row.title.clone())
        }
    }
}

/// **The GROUP id the playlist's rows stand in.**
const GROUP: GroupId = GroupId(0);

/// **The element base for the playlist's rows:** each row is `ROW_BASE + index`.
const ROW_BASE: u32 = 0x2000;

fn row_elem(index: usize) -> u32 {
    ROW_BASE + index as u32
}

pub fn row_index(elem: u32) -> Option<usize> {
    elem.checked_sub(ROW_BASE).map(|i| i as usize)
}

impl<H: AppLike> Focusable<H> for PlaylistOverlayState {
    fn groups(&self, _cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        if self.rows.is_empty() {
            return;
        }
        out.push(GroupSpec {
            id: GROUP,
            kind: GroupKind::Column,
            seat: Seat::Remembered,
            reachable: AxisMask::VERTICAL,
            edge: [EdgeRule::Stop; 4],
            extent: Rect::new(0.0, 0.0, 0.0, self.rows.len() as f32 * 60.0),
            len: self.rows.len(),
            elem: ElemKind::Bare,
        });
    }
    fn group_of(&self, key: &u32, _cx: &Cx<'_, H>) -> Option<GroupId> {
        row_index(*key).map(|_| GROUP)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _cx: &Cx<'_, H>) -> Step<u32> {
        let Some(i) = row_index(key.elem) else { return Step::Edge; };
        let delta = match dir {
            Dir::Up => -1,
            Dir::Down => 1,
            _ => return Step::Edge,
        };
        let new = (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize;
        Step::Move(FocusKey { entry: key.entry, elem: row_elem(new) })
    }
    fn place(&self, elem: &u32, _cx: &Cx<'_, H>, _at: At) -> Option<Placed> {
        let i = row_index(*elem)?;
        let row_h = 60.0;
        let y = i as f32 * row_h;
        let rect = Rect::new(0.0, y, 1200.0, row_h);
        Some(Placed { rect, rest_rect: rect, clip: Rect::FULL, index: Some(i as u32) })
    }
    fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        if row_index(want.elem).map_or(false, |i| i < self.rows.len()) {
            want
        } else {
            FocusKey { entry: want.entry, elem: row_elem(self.selected) }
        }
    }
    fn seat(&self, _g: GroupId, _from: Placed, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        FocusKey { entry: EntryId(0), elem: row_elem(self.selected) }
    }
    fn a11y(&self, elem: &u32, _cx: &Cx<'_, H>) -> Option<A11y<'_>> {
        let i = row_index(*elem)?;
        let _row = self.rows.get(i)?;
        let mut path = A11yPath::new().name("playlist");
        if i == self.current {
            path = path.name("playing");
        }
        path = path.index(i);
        let label = self.row_label(i).unwrap_or_default();
        Some(A11y::new(path, Role::Row).with_label(label))
    }
    fn a11y_elems(&self, g: GroupId, _cx: &Cx<'_, H>, out: &mut Vec<u32>) {
        if g == GROUP {
            for i in 0..self.rows.len() {
                out.push(row_elem(i));
            }
        }
    }
}

/// **The playlist overlay's draw**: paints every queue row as a text line.
pub fn draw(state: &PlaylistOverlayState, q: Painter) {
    let focused_idx = state.selected;
    let current_idx = state.current;
    let row_h = 60.0;
    let start_y = 140.0;
    for (i, row) in state.rows.iter().enumerate() {
        let rect = Rect::new(96.0, start_y + i as f32 * row_h, 1200.0, row_h);
        let label = if row.kind == "episode" {
            format!("S{}E{} {}", row.season, row.index, row.title)
        } else {
            row.title.clone()
        };
        let current = i == current_idx;
        let focused = i == focused_idx;
        draw_row(q, rect, &label, current, focused);
    }
}

/// **Draw one playlist row**: the row's title, with the playing row highlighted.
fn draw_row(q: Painter, rect: Rect, label: &str, current: bool, focused: bool) {
    let ink = if current {
        theme::TEXT_PRIMARY
    } else if focused {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_SECONDARY
    };
    let size = if current { theme::size::BODY } else { theme::size::LABEL };
    let Ok(c_label) = std::ffi::CString::new(label) else { return };
    let mut label_widget = plx_ui::label::Label::new(c_label.as_ptr(), size, ink);
    if current {
        label_widget = label_widget.bold();
    }
    label_widget.draw(q, rect);
}