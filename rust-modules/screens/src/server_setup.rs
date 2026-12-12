//! First-run local Plex server setup: discover on the LAN or connect to a private origin directly.

use plx_machine::machine::{
    Canon, Cx, Delivery, Effects, EntryId, FocusKey, GroupId, Handled, Host, InputKind, Key,
    LogicalState, Machine, Measure,
};
use plx_session::auth::{self, Phase};
use plx_ui::a11y::{A11y, A11yPath, Role};
use plx_ui::frame::Budget;
use plx_ui::hstack::{Align, HStack};
use plx_ui::label::HAlign;
use plx_ui::route_screen::{RouteGround, RouteLayout};
use plx_ui::screen::{
    Activate, At, AxisMask, Dir, DrawFrame, EdgeRule, ElemKind, FocusSource, Focusable, GroupKind,
    GroupSpec, HitSource, Hover, Placed, RenderStrategy, Screen, ScreenEvent, Seat, Step, Stop,
};
use plx_ui::text_buffer::TextBuffer;
use plx_ui::text_view::TextView;
use plx_ui::widgets::{Button, StatusOverlay};
use plx_ui::{theme, Env, Painter, Rect, View};

use super::registry::{word, AppFx, AppLike, AuthLike};

const ADDRESS: u32 = 0;
const CONNECT: u32 = 1;
const DISCOVER: u32 = 2;
const GROUP: GroupId = GroupId(0);
const FIELD_H: f32 = 76.0;

struct SetupState {
    phase: u8,
    editing: bool,
    address: String,
    message: String,
}

impl LogicalState for SetupState {
    fn write(&self, w: &mut Canon) {
        w.u8(self.phase)
            .bool(self.editing)
            .str(&self.address)
            .str(&self.message);
    }
    fn probe(&self, out: &mut String) {
        out.push_str(&format!(
            "server_setup phase={} editing={} address={:?} message={:?}",
            self.phase, self.editing, self.address, self.message
        ));
    }
}

pub struct ServerSetupScreen {
    entry: EntryId,
    phase: Phase,
    address: TextBuffer,
    editing: bool,
    server_error: String,
    input_error: Option<String>,
    acknowledged_warning: Option<auth::owner::PersistenceWarningKey>,
    ground: RouteGround,
    state: SetupState,
}

impl ServerSetupScreen {
    pub fn new(entry: EntryId, auth: auth::SessionRead<'_>) -> Self {
        let mut screen = Self {
            entry,
            phase: auth.0.phase,
            address: TextBuffer::new(String::new(), 0),
            editing: false,
            server_error: auth.0.error.to_string(),
            input_error: None,
            acknowledged_warning: None,
            ground: RouteGround::new(),
            state: SetupState {
                phase: 0,
                editing: false,
                address: String::new(),
                message: String::new(),
            },
        };
        screen.sync_state();
        screen
    }

    fn key(&self, elem: u32) -> FocusKey<u32> {
        FocusKey {
            entry: self.entry,
            elem,
        }
    }

    fn rects(&self, measure: &dyn Measure) -> [Rect; 3] {
        let layout = RouteLayout::screen();
        let field = Rect::new(
            layout.content.x,
            layout.content.y + layout.content.h * 0.35,
            layout.content.w,
            FIELD_H,
        );
        let connect = plx_os::i18n::msg::browse_server_setup_connect_c();
        let discover = plx_os::i18n::msg::browse_server_setup_discover_c();
        let widths = [
            Button::pill_w_measured(connect, theme::size::BODY, false, None, measure),
            Button::pill_w_measured(discover, theme::size::BODY, false, None, measure),
        ];
        let row = HStack::widths(
            &widths,
            theme::space::MD,
            Align::Centre(layout.content.cx()),
        );
        let y = field.y + field.h + theme::space::LG;
        let mut spans = row.placed();
        let first = spans.next().expect("connect button");
        let second = spans.next().expect("discover button");
        [
            field,
            Rect::new(first.x, y, first.w, StatusOverlay::CTRL_H),
            Rect::new(second.x, y, second.w, StatusOverlay::CTRL_H),
        ]
    }

    fn sync_state(&mut self) {
        self.state.phase = phase_code(self.phase);
        self.state.editing = self.editing;
        self.state.address.clear();
        self.state.address.push_str(self.address.text());
        self.state.message.clear();
        if let Some(message) = &self.input_error {
            self.state.message.push_str(message);
        } else if self.phase == Phase::Error {
            self.state.message.push_str(&self.server_error);
        }
    }

    fn close_keyboard<H: Host<Elem = u32, Fx = AppFx, Msg = super::registry::AppMsg>>(
        &mut self,
        fx: &mut Effects<'_, H>,
    ) {
        if !self.editing {
            return;
        }
        self.editing = false;
        if let plx_machine::machine::MachineId::Instance(instance) = fx.from() {
            fx.push(plx_machine::machine::Fx::Deliver(
                plx_machine::machine::MachineId::Instance(instance),
                Delivery::Keyboard { up: false },
            ));
        }
        self.sync_state();
    }

    fn open_keyboard<H: Host<Elem = u32, Fx = AppFx, Msg = super::registry::AppMsg>>(
        &mut self,
        fx: &mut Effects<'_, H>,
    ) {
        if self.editing {
            return;
        }
        self.editing = true;
        if let plx_machine::machine::MachineId::Instance(instance) = fx.from() {
            fx.push(plx_machine::machine::Fx::Deliver(
                plx_machine::machine::MachineId::Instance(instance),
                Delivery::Keyboard { up: true },
            ));
        }
        self.sync_state();
    }

    fn activate<H: AuthLike>(&mut self, elem: u32, fx: &mut Effects<'_, H>) {
        match elem {
            ADDRESS => self.open_keyboard(fx),
            CONNECT => {
                let Some(origin) = local_origin(self.address.text()) else {
                    self.input_error =
                        Some(plx_os::i18n::msg::browse_server_setup_invalid_address().to_owned());
                    self.sync_state();
                    return;
                };
                self.input_error = None;
                fx.push(plx_machine::machine::Fx::App(AppFx::Session(
                    auth::SessionCmd::ConnectLocalServer { origin },
                )));
            }
            DISCOVER => {
                self.input_error = None;
                fx.push(plx_machine::machine::Fx::App(AppFx::Session(
                    auth::SessionCmd::DiscoverLocalServers,
                )));
            }
            _ => {}
        }
        self.sync_state();
    }

    fn draw_setup<H: AppLike>(&self, f: &mut DrawFrame<'_, '_, H>) {
        let p = f.painter;
        let layout = RouteLayout::screen();
        let labels = self.rects(f.measure);
        layout.draw_narrative(
            p,
            None,
            plx_os::i18n::msg::browse_server_setup_title(),
            plx_os::i18n::msg::browse_server_setup_instructions(),
            f.measure,
        );

        TextView::new(
            plx_os::i18n::msg::browse_server_setup_address(),
            theme::size::CAPTION,
            theme::TEXT_SECONDARY,
        )
        .h(HAlign::Left)
        .draw(
            p,
            Rect::new(
                labels[ADDRESS as usize].x,
                labels[ADDRESS as usize].y - theme::size::CAPTION as f32 - theme::space::SM,
                labels[ADDRESS as usize].w,
                0.0,
            ),
        );
        let focused = f.focus.current.map(|key| key.elem);
        let value = if self.address.text().is_empty() {
            plx_os::i18n::msg::browse_server_setup_address_hint()
        } else {
            self.address.text()
        };
        let value = std::ffi::CString::new(value).unwrap_or_default();
        Button::new(value.as_ptr(), theme::size::BODY, labels[ADDRESS as usize])
            .focused(focused == Some(ADDRESS))
            .draw(&Env::inert(), p);
        Button::new(
            plx_os::i18n::msg::browse_server_setup_connect_c().as_ptr(),
            theme::size::BODY,
            labels[CONNECT as usize],
        )
        .focused(focused == Some(CONNECT))
        .draw(&Env::inert(), p);
        Button::new(
            plx_os::i18n::msg::browse_server_setup_discover_c().as_ptr(),
            theme::size::BODY,
            labels[DISCOVER as usize],
        )
        .focused(focused == Some(DISCOVER))
        .draw(&Env::inert(), p);

        let message = if self.phase == Phase::Discovering {
            plx_os::i18n::msg::browse_login_finding().to_owned()
        } else if let Some(message) = &self.input_error {
            message.clone()
        } else if self.phase == Phase::Error {
            self.server_error.clone()
        } else {
            String::new()
        };
        if !message.is_empty() {
            TextView::new(&message, theme::size::CAPTION, theme::TEXT_SECONDARY)
                .max_lines(3)
                .draw(
                    p,
                    Rect::new(
                        layout.content.x,
                        labels[CONNECT as usize].y + labels[CONNECT as usize].h + theme::space::LG,
                        layout.content.w,
                        0.0,
                    ),
                );
        }

        for elem in [ADDRESS, CONNECT, DISCOVER] {
            let rect = labels[elem as usize];
            f.stop(
                p,
                Stop {
                    key: self.key(elem),
                    rect,
                    rest_rect: rect,
                    clip: Rect::FULL,
                    hover: Hover::Focus,
                    activate: Activate::Direct,
                },
            );
        }
    }
}

fn phase_code(phase: Phase) -> u8 {
    match phase {
        Phase::Idle => 0,
        Phase::Creating => 1,
        Phase::Waiting => 2,
        Phase::Discovering => 3,
        Phase::Profiles => 4,
        Phase::Switching => 5,
        Phase::Ready => 6,
        Phase::Error => 7,
        Phase::Deleted => 8,
    }
}

fn local_origin(address: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() {
        return None;
    }
    let raw = if address.starts_with("http://") || address.starts_with("https://") {
        address.to_owned()
    } else if let Ok(ip) = address.parse::<std::net::Ipv4Addr>() {
        format!("http://{ip}:32400")
    } else if let Ok(ip) = address.parse::<std::net::Ipv6Addr>() {
        format!("http://[{ip}]:32400")
    } else if (address.starts_with('[') && address.contains("]:"))
        || address.matches(':').count() == 1
    {
        format!("http://{address}")
    } else {
        format!("http://{address}:32400")
    };
    let origin = plx_plex::plex::Origin::parse(&raw)?;
    plx_plex::plex::session::anonymous_local_origin(&origin).then(|| origin.base())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use plx_machine::machine::{FocusRead, Host, InputOwner, PressRead};
    use plx_session::auth::owner::{ProfileScope, SessionSnapshot};
    use std::sync::Arc;

    #[test]
    fn local_server_address_defaults_the_port_and_accepts_local_origins_only() {
        assert_eq!(
            local_origin("192.168.1.25").as_deref(),
            Some("http://192.168.1.25:32400")
        );
        assert_eq!(
            local_origin("192.168.1.25:32500").as_deref(),
            Some("http://192.168.1.25:32500")
        );
        assert_eq!(
            local_origin("media.local").as_deref(),
            Some("http://media.local:32400")
        );
        assert_eq!(
            local_origin("fd12:3456::1").as_deref(),
            Some("http://[fd12:3456::1]:32400")
        );
        assert_eq!(
            local_origin("[fd12:3456::1]:32500").as_deref(),
            Some("http://[fd12:3456::1]:32500")
        );
        assert!(local_origin("203.0.113.8").is_none());
        assert!(local_origin("https://example.com").is_none());
        assert!(local_origin("").is_none());
    }

    struct SetupHost;

    impl Host for SetupHost {
        type Arg = super::super::family::SettingsPage;
        type Fx = super::super::registry::AppFx;
        type Msg = super::super::registry::AppMsg;
        type Elem = u32;
        type Views<'a> = (
            auth::SessionRead<'a>,
            &'a super::super::registry::ScreenInputs,
        );
        type Init = super::super::family::NoInit;
        type Memory = ();
    }

    impl super::super::registry::ScreenInputsLike for SetupHost {
        fn screen_inputs<'a>(cx: &Cx<'a, Self>) -> &'a super::super::registry::ScreenInputs {
            cx.views.1
        }
    }

    impl AuthLike for SetupHost {
        fn auth<'a>(cx: &Cx<'a, Self>) -> auth::SessionRead<'a> {
            cx.views.0
        }
    }

    fn snapshot() -> SessionSnapshot {
        SessionSnapshot {
            flow_epoch: 0,
            phase: Phase::Idle,
            qr_generation: 0,
            code: Arc::from(""),
            png: Arc::from(Vec::<u8>::new()),
            code_replaced: false,
            users: Arc::from(Vec::<auth::UserTile>::new()),
            seated: Arc::from(""),
            error: Arc::from(""),
            pin_denied: false,
            profile: None,
            scope: ProfileScope(0),
            delete_leftovers: 0,
            persistence_warning: None,
            incident: None,
            link_trouble: false,
            discovery_retry: None,
            plaintext: None,
            account: None,
            switch_refused: false,
            readout_back_resumes: false,
            picker: auth::Picker::Boot,
            dev_session: false,
        }
    }

    pub(crate) fn server_setup_conforms() -> plx_ui::a11y::Namespaces {
        let _serial = plx_base::testlock::serial();
        let snapshot = snapshot();
        let inputs = super::super::registry::ScreenInputs::default();
        let measure = plx_ui::fixture::FixtureMeasure;
        let cx = Cx {
            views: (snapshot.read(), &inputs),
            tick: plx_machine::machine::Tick::default(),
            measure: &measure,
            press: PressRead::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            focus: FocusRead {
                current: None,
                ..Default::default()
            },
            owner: InputOwner::Entry(EntryId(0)),
        };
        let screen = ServerSetupScreen::new(EntryId(0), snapshot.read());
        vec![plx_ui::a11y::conform::<SetupHost, _>(&screen, &cx)]
    }
}

impl<H: AuthLike> Machine<H> for ServerSetupScreen {
    type Ev = ScreenEvent<H>;
    fn step(&mut self, ev: &Self::Ev, cx: &Cx<'_, H>, fx: &mut Effects<'_, H>) -> Handled {
        match ev {
            ScreenEvent::Tick(_) => {
                let snapshot = H::auth(cx).0;
                self.phase = snapshot.phase;
                self.server_error = snapshot.error.to_string();
                if let Some(warning) = snapshot.persistence_warning {
                    if self.acknowledged_warning != Some(warning.key) {
                        self.acknowledged_warning = Some(warning.key);
                        fx.push(plx_machine::machine::Fx::App(AppFx::Session(
                            auth::SessionCmd::AcknowledgePersistenceWarning { key: warning.key },
                        )));
                    }
                } else {
                    self.acknowledged_warning = None;
                }
                self.sync_state();
                Handled::Yes
            }
            ScreenEvent::Activate(elem) => {
                self.activate(*elem, fx);
                Handled::Yes
            }
            ScreenEvent::PressCommit(_) => {
                if let Some(key) = cx.focus.current {
                    if key.entry == self.entry {
                        self.activate(key.elem, fx);
                    }
                }
                Handled::Yes
            }
            ScreenEvent::Input(input) => match &input.kind {
                InputKind::SystemKeyboard(up) => {
                    self.editing = *up;
                    self.sync_state();
                    Handled::Yes
                }
                InputKind::Text(edit) if self.editing => {
                    self.address.edit(edit);
                    self.input_error = None;
                    self.sync_state();
                    Handled::Yes
                }
                InputKind::Key { key, sym, edge, .. }
                    if *edge != plx_machine::machine::Edge::Up && self.editing =>
                {
                    match (*key, *sym) {
                        (Key::Left, _) => self.address.edit(&plx_machine::machine::TextEdit::Left),
                        (Key::Right, _) => {
                            self.address.edit(&plx_machine::machine::TextEdit::Right)
                        }
                        (_, plx_ui::consts::SDLK_BACKSPACE) => self
                            .address
                            .edit(&plx_machine::machine::TextEdit::Backspace),
                        (_, plx_ui::consts::SDLK_CLEAR) => {
                            self.address.edit(&plx_machine::machine::TextEdit::Clear)
                        }
                        (Key::Back | Key::Ok, _) => {
                            self.close_keyboard(fx);
                            return Handled::Yes;
                        }
                        _ => return Handled::Yes,
                    }
                    self.input_error = None;
                    self.sync_state();
                    Handled::Yes
                }
                _ => Handled::No,
            },
            _ => Handled::No,
        }
    }
}

impl<H: AuthLike> Focusable<H> for ServerSetupScreen {
    fn groups(&self, cx: &Cx<'_, H>, out: &mut Vec<GroupSpec>) {
        let rects = self.rects(cx.measure);
        out.push(GroupSpec {
            id: GROUP,
            kind: GroupKind::Free,
            seat: Seat::First,
            reachable: AxisMask::BOTH,
            edge: [EdgeRule::Stop; 4],
            extent: rects
                .into_iter()
                .reduce(|a, b| a.union(b))
                .unwrap_or(Rect::FULL),
            len: 3,
            elem: ElemKind::Control,
        });
    }
    fn group_of(&self, elem: &u32, _cx: &Cx<'_, H>) -> Option<GroupId> {
        (*elem <= DISCOVER).then_some(GROUP)
    }
    fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _cx: &Cx<'_, H>) -> Step<u32> {
        let next = match dir {
            Dir::Left if key.elem == DISCOVER => Some(CONNECT),
            Dir::Right if key.elem == CONNECT => Some(DISCOVER),
            Dir::Down if key.elem == ADDRESS => Some(CONNECT),
            Dir::Up if key.elem == CONNECT || key.elem == DISCOVER => Some(ADDRESS),
            _ => None,
        };
        next.map_or(Step::Edge, |elem| Step::Move(self.key(elem)))
    }
    fn place(&self, elem: &u32, cx: &Cx<'_, H>, _at: At) -> Option<Placed> {
        let rect = *self.rects(cx.measure).get(*elem as usize)?;
        Some(Placed {
            rect,
            rest_rect: rect,
            clip: Rect::FULL,
            index: Some(*elem),
        })
    }
    fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        if want.elem <= DISCOVER {
            want
        } else {
            self.key(ADDRESS)
        }
    }
    fn seat(&self, _group: GroupId, _from: Placed, _cx: &Cx<'_, H>) -> FocusKey<u32> {
        self.key(ADDRESS)
    }
    fn a11y(&self, elem: &u32, _cx: &Cx<'_, H>) -> Option<A11y<'_>> {
        let (id, role, label) = match *elem {
            ADDRESS => (
                "address",
                Role::Field,
                plx_os::i18n::msg::browse_server_setup_address(),
            ),
            CONNECT => (
                "connect",
                Role::Button,
                plx_os::i18n::msg::browse_server_setup_connect(),
            ),
            DISCOVER => (
                "discover",
                Role::Button,
                plx_os::i18n::msg::browse_server_setup_discover(),
            ),
            _ => return None,
        };
        Some(A11y::new(A11yPath::new().name(id), role).with_label(label))
    }
    fn a11y_elems(&self, group: GroupId, _cx: &Cx<'_, H>, out: &mut Vec<u32>) {
        if group == GROUP {
            out.extend([ADDRESS, CONNECT, DISCOVER]);
        }
    }
}

impl<H: AuthLike> Screen<H> for ServerSetupScreen {
    fn name(&self) -> &'static str {
        word::SERVER_SETUP
    }
    fn state(&self) -> &dyn LogicalState {
        &self.state
    }
    fn crumb(&self, _cx: &Cx<'_, H>) -> Option<std::borrow::Cow<'_, str>> {
        None
    }
    fn prepare(&mut self, _budget: &mut Budget, _cx: &Cx<'_, H>) {}
    fn draw(&mut self, f: &mut DrawFrame<'_, '_, H>) {
        self.ground.draw_default(Painter::root());
        self.draw_setup(f);
    }
    fn render(&self) -> RenderStrategy {
        RenderStrategy::Page
    }
    fn focus_source(&self) -> FocusSource {
        FocusSource::Engine
    }
    fn hit_source(&self) -> HitSource {
        HitSource::Engine
    }
}

