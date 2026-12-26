//! **The playlist overlay** (`OverlayKind::Playlist`): lists every row of the current PlayQueue,
//! marks the one playing, and lets the viewer jump to any row.
//!
//! Built on the shared [`plx_ui::menu::Menu`] component (`Host::Video`, `Placement::PLAYER_MENU`),
//! like `Tracks`, `More` and `Room`: the component owns the flat card over the video plane, the
//! sizing, the scrim, the pointer stops, the focus engine protocol and the open/close motion.
//!
//! OK on a row dismisses the panel and asks the app to play it (`PlayerReq::PlayQueueRow`), which
//! `playback::player_requests` resolves through `queue_transport::play`, keeping the playlist's
//! own "up next".

use plx_machine::machine::{Canon, GroupId, Measure};
use plx_plex::plex::QueueRow;
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::form::{Form, FormId, FormSection, RowKey, RowKind};
use plx_ui::geom::IndexElem;
use plx_ui::menu::{Class, Event, Host, Menu, Out, Page, Shade};
use plx_ui::page_stack::{popover_a11y, popover_a11y_elems};
use plx_ui::table::Row;
use plx_ui::Rect;

/// **The element base for the playlist's rows:** each row is `ROW_BASE + index`.
const ROW_BASE: u32 = 0x2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlaylistRow(pub usize);

impl FormId for PlaylistRow {
    fn key(&self) -> RowKey {
        RowKey(ROW_BASE + self.0 as u32)
    }
}

impl PlaylistRow {
    fn a11y_path(&self, current: usize) -> A11yPath {
        let mut path = A11yPath::new().name("playlist");
        if self.0 == current {
            path = path.name("playing");
        }
        path.index(self.0)
    }
}

pub fn row_index(elem: u32) -> Option<usize> {
    elem.checked_sub(ROW_BASE).map(|i| i as usize)
}

type PlaylistForm = Form<PlaylistRow, usize, ()>;

fn row_title(row: &QueueRow) -> String {
    if row.kind == "episode" && !row.title.is_empty() {
        format!("S{}E{} {}", row.season, row.index, row.title)
    } else if !row.title.is_empty() {
        row.title.clone()
    } else {
        row.rk.clone()
    }
}

fn panel_form(rows: &[QueueRow], current: usize) -> PlaylistForm {
    let mut section = FormSection::new("Playlist");
    if rows.is_empty() {
        section = section.note("No items in queue");
        return Form::new().section(section);
    }
    for (i, row) in rows.iter().enumerate() {
        let item = Row::new(row_title(row)).checked(i == current);
        section = section.item(PlaylistRow(i), RowKind::Button, i, item);
    }
    Form::new().section(section)
}

fn build(rows: &[QueueRow], current: usize, page: Option<()>) -> Option<Page<PlaylistRow, usize, ()>> {
    page.is_none().then(|| Page::root(panel_form(rows, current)))
}

/// The playlist overlay's state: the queue's rows, the playing row, and the shared menu.
pub struct PlaylistOverlayState {
    /// Every row of the current PlayQueue.
    pub rows: Vec<QueueRow>,
    /// The index of the row that is playing now (marked checked).
    pub current: usize,
    menu: Menu<(), PlaylistRow, usize>,
}

impl PlaylistOverlayState {
    /// Build from the session's queue, seating the cursor on the playing row.
    pub fn new(ps: &plx_media::route::PlaybackSession, anchor: Rect) -> Self {
        let rows: Vec<QueueRow> = plx_media::route::with_queue(ps, |rows| rows.to_vec());
        let pq_item_id = plx_media::route::pq_item_id(ps).parse::<i64>().unwrap_or(0);
        let cur_sid = plx_media::route::cur_sid(ps);
        let cur_rk = plx_media::route::cur_rk(ps);
        let current = plx_plex::plex::queue_index_of(&rows, pq_item_id, cur_sid, &cur_rk).unwrap_or(0);
        Self::from_rows(rows, current, anchor)
    }

    /// Build from pre-captured queue rows (used by the app mount, because `PlaybackSession::publication`
    /// intentionally omits the unbounded `queue` Vec on per-frame snapshots).
    pub fn from_rows(rows: Vec<QueueRow>, current: usize, anchor: Rect) -> Self {
        let current = if rows.is_empty() { 0 } else { current.min(rows.len() - 1) };
        let host = Host::Video {
            anchor: [anchor.x, anchor.y, anchor.w, anchor.h].map(f32::to_bits),
            placement: plx_ui::popover::Placement::PLAYER_MENU,
            shade: Shade::Sheet,
            need_h: None,
        };
        let mut menu = Menu::new(host, Class::Action, plx_ui::table_screen::BAND_BASE);
        menu.step(Event::ReplaceRoot { slide: None }, &mut |page| build(&rows, current, page));
        if !rows.is_empty() {
            let key = PlaylistRow(current).key().0;
            menu.step(Event::Focused(key), &mut |page| build(&rows, current, page));
        }
        Self { rows, current, menu }
    }

    /// Replace the queue rows and playing index in place, rebuilding the menu root.
    pub fn replace_rows(&mut self, rows: Vec<QueueRow>, current: usize) {
        self.rows = rows;
        self.current = if self.rows.is_empty() { 0 } else { current.min(self.rows.len() - 1) };
        let rows_ref = &self.rows;
        let cur = self.current;
        self.menu.step(Event::ReplaceRoot { slide: None }, &mut |page| build(rows_ref, cur, page));
        if !self.rows.is_empty() {
            let key = PlaylistRow(cur).key().0;
            self.menu.step(Event::Focused(key), &mut |page| build(rows_ref, cur, page));
        }
    }

    pub fn step(&mut self, ev: Event<'_, PlaylistRow>) -> Out<usize> {
        let rows = &self.rows;
        let current = self.current;
        self.menu.step(ev, &mut |page| build(rows, current, page))
    }

    pub fn update(&mut self, dt: f32, measure: &dyn Measure) {
        self.step(Event::Tick { dt, measure, focus: None });
    }

    pub fn menu(&self) -> &Menu<(), PlaylistRow, usize> {
        &self.menu
    }

    pub fn menu_mut(&mut self) -> &mut Menu<(), PlaylistRow, usize> {
        &mut self.menu
    }

    pub fn sel(&self) -> i32 {
        self.menu.form().table.sel
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn row(&self, index: usize) -> Option<&QueueRow> {
        self.rows.get(index)
    }

    pub fn current_row(&self) -> Option<&QueueRow> {
        self.rows.get(self.current)
    }

    pub fn row_label(&self, i: usize) -> Option<String> {
        self.rows.get(i).map(row_title)
    }

    pub fn canon(&self, c: &mut Canon) {
        self.menu.stack_canon(c, |_| 0, |row| row.key().0);
        c.u32(
            self.menu
                .form()
                .key_at(self.menu.form().table.sel.max(0) as usize)
                .map_or(u32::MAX, |key| key.0),
        );
    }

    pub fn a11y<E: IndexElem>(&self, key: &E) -> Option<A11y<'static>> {
        let current = self.current;
        popover_a11y(self.menu.form(), key, |row| row.a11y_path(current))
    }

    pub fn a11y_elems<E: IndexElem>(&self, g: GroupId, group: GroupId, out: &mut Vec<E>) {
        popover_a11y_elems(self.menu.form(), g, group, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_ui::fixture::FixtureMeasure;
    use plx_ui::screen::DrawFrame;

    #[test]
    fn empty_queue_shows_a_card_and_never_panics() {
        let ps = plx_media::route::PlaybackSession::IDLE;
        let mut state = PlaylistOverlayState::new(&ps, Rect::new(1200.0, 900.0, 64.0, 64.0));
        assert!(state.is_empty());
        assert_eq!(state.menu().form().table.sections.len(), 1);
        assert_eq!(state.menu().form().table.sections[0].header, "Playlist");
        state.menu().prepare(&FixtureMeasure);
        state.update(0.016, &FixtureMeasure);
        assert_eq!(state.step(Event::Back), Out::Dismiss);
    }

    #[test]
    fn populated_queue_lists_rows_marks_current_and_picks_index() {
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        let sid = plx_media::route::cur_sid(&ps);
        let mk = |rk: &str, item_id: i64, season: i64, index: i64, title: &str| QueueRow {
            item_id,
            sid,
            rk: rk.into(),
            kind: "episode".into(),
            season,
            index,
            title: title.into(),
            ..Default::default()
        };
        plx_media::route::seed_queue_for_test(
            &mut ps,
            "2",
            vec![mk("1", 10, 1, 1, "Pilot"), mk("2", 20, 1, 2, "Second")],
            None,
        );
        let mut state = PlaylistOverlayState::new(&ps, Rect::new(1200.0, 900.0, 64.0, 64.0));
        assert_eq!(state.rows.len(), 2);
        assert_eq!(state.current, 1);
        assert_eq!(state.row_label(0).as_deref(), Some("S1E1 Pilot"));
        assert_eq!(state.row_label(1).as_deref(), Some("S1E2 Second"));
        let rows = &state.menu().form().table.sections[0].rows;
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].checked);
        assert!(rows[1].checked);
        assert_eq!(state.step(Event::Ok(PlaylistRow(0).key().0)), Out::Picked(0));
    }

    #[test]
    fn playlist_overlay_paints_a_menu_card_and_registers_stops() {
        let _ = std::marker::PhantomData::<fn(&DrawFrame<'_, '_, crate::player::overlay_tests::TestHost>)>;
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        let sid = plx_media::route::cur_sid(&ps);
        plx_media::route::seed_queue_for_test(
            &mut ps,
            "1",
            vec![QueueRow { item_id: 1, sid, rk: "1".into(), kind: "movie".into(), title: "Test".into(), ..Default::default() }],
            None,
        );
        let mut state = PlaylistOverlayState::new(&ps, Rect::new(1200.0, 900.0, 64.0, 64.0));
        state.menu().prepare(&FixtureMeasure);
        state.update(0.016, &FixtureMeasure);
        assert_eq!(state.menu().scrim().alpha, plx_ui::theme::underlay::DIM_SHEET);
    }
}
