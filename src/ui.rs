//! egui UI.
//!
//! Layout:
//! - **Account cards** (left): one card per account of Steam's
//!   `config\loginusers.vdf` — a single row as high as the avatar: the avatar
//!   on the left; right of it, on three lines, the nickname in bold, the
//!   login followed by the SteamID64 and the CS2 friend code (a click copies
//!   them), and the buttons — `Start`, an almost invisible `|`, then
//!   `Low video settings` and `Open user data`. A `Reload` button re-reads
//!   the VDF.
//! - A **right panel** that lists the accounts that are currently running,
//!   each with a `stop` and a `restart` button.
//! - A **status bar** pinned to the bottom of the window: the progress bar
//!   while a launch runs, the last message otherwise (it stays visible even
//!   with many accounts / a scrollbar).
//!
//! The look is Steam's: a dark blue-grey, light blue accents, and the fonts
//! of Windows (see [`install_fonts`]).

use crate::icons::{self, Icon};
use crate::model::Account;
use crate::platform::LaunchProgress;
use crate::procs::RunningInstance;
use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Sense, Stroke};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ----------------------------------------------------------------------------
// The colours — Steam's palette.
// ----------------------------------------------------------------------------

/// Steam's dark charcoal: the background of the window.
const BG: Color32 = Color32::from_rgb(0x16, 0x19, 0x1f);
/// Steam's blue-grey: the cards and the panels.
const CARD: Color32 = Color32::from_rgb(0x1b, 0x28, 0x38);
/// The card under the pointer.
const CARD_HOVER: Color32 = Color32::from_rgb(0x22, 0x31, 0x46);
/// The outline of a card.
const CARD_STROKE: Color32 = Color32::from_rgb(0x2a, 0x3b, 0x50);
/// The outline and the dot of an account that is running.
const RUNNING: Color32 = Color32::from_rgb(0x57, 0xcd, 0x62);
/// Steam's light blue: the accent.
const ACCENT: Color32 = Color32::from_rgb(0x66, 0xc0, 0xf4);
/// Steam's body text, and its dimmed form for what is secondary.
const TEXT: Color32 = Color32::from_rgb(0xc6, 0xd4, 0xdf);
const TEXT_DIM: Color32 = Color32::from_rgb(0x8f, 0xa6, 0xb8);
/// A button: Steam's blue-grey, a step lighter under the pointer.
const BUTTON: Color32 = Color32::from_rgb(0x2a, 0x3b, 0x50);
const BUTTON_HOVER: Color32 = Color32::from_rgb(0x36, 0x4c, 0x66);
/// The start button: the green of Steam's play buttons.
const START: Color32 = Color32::from_rgb(0x5c, 0x9e, 0x31);
/// The stop button: a muted red.
const STOP: Color32 = Color32::from_rgb(0x8b, 0x33, 0x33);
/// An error message.
const ERROR: Color32 = Color32::from_rgb(0xff, 0x74, 0x74);
/// A warning message.
const WARN: Color32 = Color32::from_rgb(0xff, 0xc9, 0x5c);

/// The colours of the avatar that stands in for a picture that is not (yet)
/// there — picked by the SteamID of the account, so it keeps its colour.
const AVATAR_COLORS: [Color32; 10] = [
    Color32::from_rgb(0x5e, 0x35, 0xb1),
    Color32::from_rgb(0x1e, 0x88, 0xe5),
    Color32::from_rgb(0x00, 0x89, 0x7b),
    Color32::from_rgb(0x43, 0xa0, 0x47),
    Color32::from_rgb(0xfb, 0x8c, 0x00),
    Color32::from_rgb(0xe5, 0x39, 0x35),
    Color32::from_rgb(0x8e, 0x24, 0xaa),
    Color32::from_rgb(0x00, 0xac, 0xc1),
    Color32::from_rgb(0x6d, 0x4c, 0x41),
    Color32::from_rgb(0x7c, 0xb3, 0x42),
];

// ----------------------------------------------------------------------------
// The layout.
// ----------------------------------------------------------------------------

/// Height of the status bar at the bottom of the window.
const STATUS_BAR_HEIGHT: f32 = 28.0;
/// Width of the right panel with the running accounts.
const RUNNING_PANEL_WIDTH: f32 = 252.0;
/// The padding inside an account card.
const CARD_PADDING: i8 = 12;
/// The rounded corners of a card.
const CARD_RADIUS: u8 = 8;
/// The edge of the avatar of a card — and so the height of a card's row:
/// the three lines next to the avatar fit into it.
const AVATAR_SIZE: f32 = 84.0;
/// The rounded corners of an avatar.
const AVATAR_RADIUS: u8 = 14;
/// The room between the avatar and the text next to it.
const AVATAR_GAP: f32 = 14.0;
/// The edge of the small avatar in the panel of the running accounts.
const SMALL_AVATAR: f32 = 36.0;
/// The room between the three lines of a card.
const LINE_GAP: f32 = 4.0;
/// The height of the row of the nickname (the avatar is centred on the lines
/// next to it, this only lines the nickname up with the state at the right).
const NICKNAME_ROW: f32 = 24.0;
/// The least width the login keeps on its line — below it the codes move
/// onto a line of their own instead.
const MIN_LOGIN_WIDTH: f32 = 90.0;
/// The almost invisible `|` between `Start` and the buttons after it: one
/// pixel wide (the room around it comes from the gaps of the row).
const DELIMITER_WIDTH: f32 = 1.0;
/// The colour of that line — a shade of the card, barely visible.
const DELIMITER: Color32 = Color32::from_rgb(0x30, 0x42, 0x59);
/// The gap between the header of the list and the first card: keeps the
/// card's border clear of the scroll area's top clip edge.
const LIST_TOP_SPACE: f32 = 4.0;
/// The height of the title row of the list.
const HEADER_HEIGHT: f32 = 30.0;
/// How long the `copied` mark stays on a value after it was clicked.
const COPIED_FOR: Duration = Duration::from_millis(1600);
/// How often the list of running accounts is rebuilt.
const RUNNING_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

// ----------------------------------------------------------------------------
// Fonts.
// ----------------------------------------------------------------------------

/// The font family of bold text (the nicknames) — see [`install_fonts`].
const BOLD_FAMILY: &str = "Bold";
/// The font family of the headings — see [`install_fonts`].
const SEMIBOLD_FAMILY: &str = "Semibold";

/// The fonts of the window that were found (see [`install_fonts`]).
///
/// Windows has them; when it does not, the bundled font of egui is used and
/// the text falls back to a stronger colour instead of a heavier weight.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fonts {
    bold: bool,
    semibold: bool,
}

impl Fonts {
    /// The font of a nickname, `size` points — really bold when possible.
    fn nickname(&self, size: f32) -> egui::FontId {
        self.weight(self.bold, BOLD_FAMILY, size)
    }

    /// The font of a heading, `size` points.
    fn heading(&self, size: f32) -> egui::FontId {
        self.weight(self.semibold, SEMIBOLD_FAMILY, size)
    }

    fn weight(&self, there: bool, family: &str, size: f32) -> egui::FontId {
        if there {
            egui::FontId::new(size, egui::FontFamily::Name(family.into()))
        } else {
            egui::FontId::proportional(size)
        }
    }
}

/// Adds the fonts of Windows to the context and tells which were found.
///
/// *Segoe UI*, the font of Windows, becomes the text font (the bundled one
/// stays as a fallback for every glyph it does not have), *Segoe UI Bold* is
/// the [`BOLD_FAMILY`] of the nicknames and *Segoe UI Semibold* the
/// [`SEMIBOLD_FAMILY`] of the headings. A font that is not there is skipped.
///
/// The files are read from the system at start — nothing is shipped with the
/// program.
pub fn install_fonts(ctx: &egui::Context) -> Fonts {
    use egui::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};

    let fonts_dir = std::env::var_os("WINDIR")
        .map(|dir| PathBuf::from(dir).join("Fonts"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\Fonts"));
    // A font file as font data — `None` (and a log line) when it is missing.
    let read = |file: &str| match std::fs::read(fonts_dir.join(file)) {
        Ok(data) => Some(FontData::from_owned(data)),
        Err(e) => {
            crate::logging::warn(format!(
                "font {} not loaded ({e}) — the bundled font is used",
                fonts_dir.join(file).display()
            ));
            None
        }
    };
    // The font goes in front of the family: its glyphs win.
    let front = |family: FontFamily| {
        vec![InsertFontFamily {
            family,
            priority: FontPriority::Highest,
        }]
    };

    let mut found = Fonts::default();

    if let Some(data) = read("segoeui.ttf") {
        ctx.add_font(FontInsert::new(
            "Segoe UI",
            data,
            front(FontFamily::Proportional),
        ));
    }
    if let Some(data) = read("segoeuib.ttf") {
        ctx.add_font(FontInsert::new(
            "Segoe UI Bold",
            data,
            front(FontFamily::Name(BOLD_FAMILY.into())),
        ));
        found.bold = true;
    }
    if let Some(data) = read("seguisb.ttf") {
        ctx.add_font(FontInsert::new(
            "Segoe UI Semibold",
            data,
            front(FontFamily::Name(SEMIBOLD_FAMILY.into())),
        ));
        found.semibold = true;
    }

    crate::logging::info(format!(
        "fonts: bold={}, semibold={}",
        found.bold, found.semibold
    ));
    found
}

/// The visuals of the dark theme: Steam's colours on egui's dark mode.
fn dark_visuals() -> egui::Visuals {
    let corner_radius = CornerRadius::same(6);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.window_stroke = Stroke::new(1.0, CARD_STROKE);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.extreme_bg_color = Color32::from_rgb(0x10, 0x14, 0x1b);
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.4);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = ERROR;

    let widgets = &mut visuals.widgets;
    for widget in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        widget.corner_radius = corner_radius;
    }
    // Separators and frames.
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, CARD_STROKE);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    // Buttons: blue-grey, lighter under the pointer, the text brighter then.
    widgets.inactive.weak_bg_fill = BUTTON;
    widgets.inactive.bg_fill = BUTTON;
    widgets.inactive.bg_stroke = Stroke::NONE;
    widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    widgets.hovered.weak_bg_fill = BUTTON_HOVER;
    widgets.hovered.bg_fill = BUTTON_HOVER;
    widgets.hovered.bg_stroke = Stroke::NONE;
    widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    widgets.active.weak_bg_fill = BUTTON;
    widgets.active.bg_fill = BUTTON;
    widgets.active.bg_stroke = Stroke::NONE;
    widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);

    visuals
}

/// Sets up the look of the window: the dark theme, the text sizes and the
/// spacing. Called once, before the first frame.
pub fn install_style(ctx: &egui::Context, fonts: &Fonts) {
    use egui::{FontId, TextStyle};

    // The window is always dark — it goes with Steam.
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals(dark_visuals());

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(11.5));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(13.0));
        style
            .text_styles
            .insert(TextStyle::Heading, fonts.heading(18.0));
    });
}

/// The status bar panel: pinned to the bottom edge of the window, without a
/// frame of its own — the bar fills it edge to edge and draws its own
/// separator line.
///
/// `exact_size` gives the panel a fixed height, so it does not jump around
/// while the content changes.
fn status_panel<R>(
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Panel::bottom("launch_progress")
        .exact_size(STATUS_BAR_HEIGHT)
        .frame(egui::Frame::NONE)
        .show_separator_line(false)
        .show(ui, add_contents)
}

// ----------------------------------------------------------------------------
// The app.
// ----------------------------------------------------------------------------

/// What the user did on a card (collected while the list is drawn and
/// carried out afterwards).
#[derive(Debug, Clone)]
enum CardAction {
    Launch(Account),
    LowVideo(Account),
    OpenUserData(Account),
    /// A value was copied to the clipboard.
    Copied(String),
    Reload,
}

/// The caption of the status bar while a launch runs.
fn caption_for(state: &LaunchProgress) -> String {
    if state.running {
        if state.account.is_empty() {
            "Launching…".to_string()
        } else {
            format!("Launching {}…", state.account)
        }
    } else {
        "Idle".to_string()
    }
}

/// The colour of the avatar that stands in for a missing picture.
fn avatar_color(steamid64: Option<u64>) -> Color32 {
    let index = (steamid64.unwrap_or(0) % AVATAR_COLORS.len() as u64) as usize;
    AVATAR_COLORS[index]
}

/// The width of `text` in `font`, in points.
fn text_width(ui: &egui::Ui, text: &str, font: egui::FontId) -> f32 {
    ui.fonts_mut(|fonts| fonts.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER))
        .size()
        .x
}

/// The width a chip with `value` takes (see [`App::id_chip`]): the digits,
/// the icon, the gap between them and the padding of the button.
fn chip_width(ui: &egui::Ui, value: &str) -> f32 {
    let size = egui::TextStyle::Body.resolve(ui.style()).size;
    let spacing = ui.spacing();
    text_width(ui, value, egui::FontId::monospace(size))
        + spacing.icon_spacing
        + icons::SIZE
        + 2.0 * spacing.button_padding.x
}

/// The height of a chip (see [`chip_width`]): its digits and the padding of
/// the button.
fn chip_height(ui: &egui::Ui) -> f32 {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    ui.fonts_mut(|fonts| fonts.row_height(&font)) + 2.0 * ui.spacing().button_padding.y
}

/// The width of a button with an icon in front of `text` (see
/// [`App::icon_button`]): the icon, the gap, the text and the padding.
fn button_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let spacing = ui.spacing();
    icons::SIZE + spacing.icon_spacing + text_width(ui, text, font) + 2.0 * spacing.button_padding.x
}

pub struct App {
    /// The accounts found in Steam's `config\loginusers.vdf` (not persisted —
    /// they are read from the VDF every time).
    steam_accounts: Vec<Account>,
    /// The accounts that are currently running (Steam and/or CS2).
    running: Vec<RunningInstance>,
    /// When the list of running accounts was read the last time.
    last_refresh: Instant,
    /// The last message for the user (shown in the status bar).
    status: String,
    /// Is the status message an error?
    status_is_error: bool,
    launch: Arc<Mutex<LaunchProgress>>,
    /// The value that was copied last, and when — the `copied` mark.
    copied: Option<(String, Instant)>,
    /// The avatars that are ready to be shown, by SteamID64.
    avatars: HashMap<u64, egui::TextureHandle>,
    /// The accounts whose avatar was asked for (so it is asked for once).
    avatar_requested: HashSet<u64>,
    /// Where the avatars are asked for, and where the loader thread hands
    /// them over.
    avatars_out: Sender<crate::avatar::Avatar>,
    avatars_in: Receiver<crate::avatar::Avatar>,
    fonts: Fonts,
    ctx: egui::Context,
}

impl App {
    pub fn new(ctx: egui::Context, fonts: Fonts) -> Self {
        let (avatars_out, avatars_in) = mpsc::channel();
        Self {
            steam_accounts: crate::steam_vdf::load_steam_accounts(),
            // The accounts that are already running (a Steam of a previous
            // session of the program is still running) — they must not be
            // started a second time.
            running: crate::procs::running_instances(),
            last_refresh: Instant::now(),
            status: String::new(),
            status_is_error: false,
            launch: Arc::new(Mutex::new(LaunchProgress::default())),
            copied: None,
            avatars: HashMap::new(),
            avatar_requested: HashSet::new(),
            avatars_out,
            avatars_in,
            fonts,
            ctx,
        }
    }

    /// Is the account already running (its Steam is still open)?
    ///
    /// An account that is already running must not be started again — the
    /// second start would fail (the profile of the user is already loaded).
    fn is_running(&self, login: &str) -> bool {
        self.running
            .iter()
            .any(|instance| instance.login.eq_ignore_ascii_case(login))
    }

    /// Is the game of the account running?
    fn game_is_running(&self, login: &str) -> bool {
        self.running
            .iter()
            .any(|instance| instance.login.eq_ignore_ascii_case(login) && instance.game_running())
    }

    /// The nickname of an account as it is set on a card: bold.
    fn nickname(&self, account: &Account) -> RichText {
        let text = RichText::new(&account.username)
            .font(self.fonts.nickname(17.0))
            .color(Color32::WHITE);
        if self.fonts.bold {
            text
        } else {
            // No bold font — a stronger colour has to do.
            text.strong()
        }
    }

    /// Shows a message in the status bar.
    fn set_status(&mut self, message: impl Into<String>, is_error: bool) {
        self.status = message.into();
        self.status_is_error = is_error;
        if is_error {
            crate::logging::error(self.status.clone());
        } else {
            crate::logging::info(self.status.clone());
        }
        self.ctx.request_repaint();
    }

    /// Starts the launch of an account in a background thread.
    fn spawn_launch(&self, acc: Account) {
        let launch = self.launch.clone();
        let ctx = self.ctx.clone();
        {
            let mut state = launch.lock().unwrap();
            state.running = true;
            state.account = acc.login.clone();
            state.progress = 0.0;
            state.notice.clear();
        }
        std::thread::spawn(move || {
            if let Err(e) = crate::platform::launch_account(&acc, &launch, &ctx) {
                crate::logging::error(format!("failed to launch '{}': {e}", acc.login));
            }
            let mut state = launch.lock().unwrap();
            state.running = false;
            state.progress = 0.0;
            drop(state);
            ctx.request_repaint();
        });
    }

    // ------------------------------------------------------------------------
    // The avatars.
    // ------------------------------------------------------------------------

    /// Asks for the avatars of the accounts that were not asked for yet.
    fn request_avatars(&mut self) {
        let wanted: Vec<u64> = self
            .steam_accounts
            .iter()
            .filter_map(|account| account.steamid64)
            .filter(|steamid64| self.avatar_requested.insert(*steamid64))
            .collect();
        if !wanted.is_empty() {
            crate::avatar::load(wanted, self.avatars_out.clone(), self.ctx.clone());
        }
    }

    /// The loader thread hands the pictures over here; they become textures
    /// (an avatar that was already shown is replaced in place).
    fn collect_avatars(&mut self) {
        while let Ok(avatar) = self.avatars_in.try_recv() {
            let image = egui::ImageData::from(avatar.image);
            match self.avatars.entry(avatar.steamid64) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().set(image, egui::TextureOptions::LINEAR);
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(self.ctx.load_texture(
                        format!("avatar-{}", avatar.steamid64),
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }
    }

    /// The avatar of a card: a square of [`AVATAR_SIZE`] at the left of the
    /// card (`left` is its left edge), aligned with the top of the lines next
    /// to it.
    ///
    /// It is deliberately not centred on the lines: the avatar is taller than
    /// the three lines together, so centring it makes it stick out above the
    /// card's content area. The card frame draws its border around everything
    /// inside it, which would put the border above the slot the card occupies
    /// — the top of the first card's border then gets cut off by the scroll
    /// area's clip edge.
    fn card_avatar(&self, ui: &mut egui::Ui, account: &Account, left: f32, lines: egui::Rect) {
        let rect = egui::Rect::from_min_size(
            egui::pos2(left, lines.top()),
            egui::vec2(AVATAR_SIZE, AVATAR_SIZE),
        );
        let steamid64 = account
            .steamid64
            .map(|id| id.to_string())
            .unwrap_or_else(|| "—".to_string());
        ui.allocate_rect(rect, Sense::hover())
            .on_hover_text(format!("SteamID64: {steamid64}"));
        self.avatar(ui, account, rect);
    }

    /// Draws the avatar of an account into `rect`: the picture, or — until it
    /// is there, or when there is none — a coloured square with a person on it.
    fn avatar(&self, ui: &egui::Ui, account: &Account, rect: egui::Rect) {
        let picture = account
            .steamid64
            .and_then(|steamid64| self.avatars.get(&steamid64));
        if let Some(texture) = picture {
            egui::Image::from_texture(texture)
                .corner_radius(AVATAR_RADIUS)
                .paint_at(ui, rect);
        } else {
            ui.painter()
                .rect_filled(rect, AVATAR_RADIUS, avatar_color(account.steamid64));
            // The person, in the middle.
            let inset = rect.width() * 0.24;
            icons::paint(ui.painter(), Icon::User, rect.shrink(inset), Color32::WHITE);
        }
    }

    // ------------------------------------------------------------------------
    // Small helpers.
    // ------------------------------------------------------------------------

    /// A button with an icon in front of its text.
    ///
    /// The icon takes the colour of the text, so it gets brighter under the
    /// pointer together with the label.
    fn icon_button(icon: Icon, text: impl Into<egui::WidgetText>) -> egui::Button<'static> {
        egui::Button::new((icons::atom(icon), text))
    }

    /// Lightens a button while the pointer is on it — the start button keeps
    /// its green that way instead of turning grey.
    fn hover_glow(ui: &egui::Ui, response: &egui::Response) {
        if response.hovered() {
            ui.painter()
                .rect_filled(response.rect, 6, Color32::from_white_alpha(30));
        }
    }

    // ------------------------------------------------------------------------
    // The account cards.
    // ------------------------------------------------------------------------

    /// One account card — a single row as high as the avatar: the avatar on
    /// the left; right of it three lines — the nickname (bold) with the state
    /// of the account at the right edge, the login with the SteamID64 and the
    /// friend code, and the buttons (`Start`, the almost invisible `|`, then
    /// `Low video settings` and `Open user data` behind it).
    ///
    /// Returns what the user did on the card and the rect the card occupies.
    ///
    /// The card is highlighted while the pointer is on it and outlined in
    /// green while the account is running. An account that is **already
    /// running** cannot be started again — its start button is disabled.
    fn account_card(
        &self,
        ui: &mut egui::Ui,
        account: &Account,
        is_launching: bool,
    ) -> (Option<CardAction>, egui::Rect) {
        let already_running = self.is_running(&account.login);
        let mut action: Option<CardAction> = None;

        // The card is a frame; its fill colour is decided after the content
        // is laid out, so it can react to the pointer. The border width is
        // set already for `begin` (it does not depend on hover): egui
        // reserves room for the border when laying out the content, and the
        // reserved margins and the painted border must agree — otherwise
        // the border sticks out of the card's slot (over the card above and,
        // for the first card, under the scroll area's clip edge).
        let border = Stroke::new(
            1.0,
            if already_running { RUNNING } else { CARD_STROKE },
        );
        let mut card = egui::Frame::NONE
            .inner_margin(Margin::same(CARD_PADDING))
            .corner_radius(CARD_RADIUS)
            .stroke(border)
            .begin(ui);
        {
            let ui = &mut card.content_ui;
            let left = ui.cursor().min.x;
            // The three lines are laid out first, with room for the avatar
            // kept free at their left; the avatar is then placed to their
            // left, aligned with their top.
            let lines = self.card_lines(ui, account, already_running, is_launching, &mut action);
            // The card is as wide as the list, however short its content is.
            ui.expand_to_include_x(ui.max_rect().right());
            self.card_avatar(ui, account, left, lines);
        };

        let response = card.allocate_space(ui);
        card.frame = card
            .frame
            .fill(if response.hovered() { CARD_HOVER } else { CARD });
        card.paint(ui);

        (action, response.rect)
    }

    /// The three lines next to the avatar of a card — the nickname, the
    /// login with the SteamIDs, the buttons — and the rect they take.
    fn card_lines(
        &self,
        ui: &mut egui::Ui,
        account: &Account,
        already_running: bool,
        is_launching: bool,
        action: &mut Option<CardAction>,
    ) -> egui::Rect {
        // `horizontal_top`, not `horizontal`: the latter starts its row with
        // the height of a button and centres in it, which would push the
        // lines off the top edge of the card.
        ui.horizontal_top(|ui| {
            ui.add_space(AVATAR_SIZE + AVATAR_GAP);
            // The lines take the rest of the width, and only as much height
            // as they need.
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = LINE_GAP;
                    self.card_nickname(ui, account, already_running, is_launching);
                    self.card_ids(ui, account, action);
                    self.card_buttons(ui, account, already_running, is_launching, action);
                },
            )
            .response
            .rect
        })
        .inner
    }

    /// The first line of a card: the nickname in bold, the state of the
    /// account at the right edge of the card.
    fn card_nickname(
        &self,
        ui: &mut egui::Ui,
        account: &Account,
        already_running: bool,
        is_launching: bool,
    ) {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), NICKNAME_ROW),
            Layout::right_to_left(Align::Center),
            |ui| {
                self.card_state(ui, account, already_running, is_launching);
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(
                    ui.available_size(),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(egui::Label::new(self.nickname(account)).truncate());
                    },
                );
            },
        );
    }

    /// The state of an account at the right edge of its card: a green
    /// `Running` while its Steam is open, a spinner while it is launched.
    fn card_state(
        &self,
        ui: &mut egui::Ui,
        account: &Account,
        already_running: bool,
        is_launching: bool,
    ) {
        let launching_this = is_launching && {
            let state = self.launch.lock().unwrap();
            state.running && state.account.eq_ignore_ascii_case(&account.login)
        };
        if launching_this {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0).color(ACCENT));
                ui.label(RichText::new("Launching…").color(ACCENT));
            });
        } else if already_running {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
                ui.painter().circle_filled(rect.center(), 4.0, RUNNING);
                let state = if self.game_is_running(&account.login) {
                    "Running · CS2"
                } else {
                    "Running"
                };
                ui.label(RichText::new(state).color(RUNNING));
            });
        }
    }

    /// The second line of a card: the login, then the SteamID64 and the CS2
    /// friend code — two chips without names (17 digits and a code like
    /// `SUCVS-FADA` speak for themselves). A click on a chip copies it.
    ///
    /// The login is cut short when the line is too narrow for it *and* the
    /// codes; only when the codes do not fit at all do they wrap onto a
    /// line of their own (the card is then taller than the avatar).
    fn card_ids(&self, ui: &mut egui::Ui, account: &Account, action: &mut Option<CardAction>) {
        let width = ui.available_width();
        let room = width - Self::ids_width(ui, account);
        if room >= MIN_LOGIN_WIDTH {
            // One line, as high as a chip; the login gets what the codes
            // leave.
            let line = chip_height(ui);
            ui.allocate_ui_with_layout(
                egui::vec2(width, line),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(room, line),
                        Layout::left_to_right(Align::Center),
                        |ui| self.card_login(ui, account),
                    );
                    self.id_chips(ui, account, action);
                },
            );
        } else {
            // Too narrow: the login takes the line, the codes wrap onto the
            // next. The row is as high as a chip from the start, so that
            // everything in it is centred the same way.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.set_row_height(chip_height(ui));
                self.card_login(ui, account);
                self.id_chips(ui, account, action);
            });
        }
    }

    /// The login of an account with a person in front of it, cut short when
    /// it does not fit.
    fn card_login(&self, ui: &mut egui::Ui, account: &Account) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), Sense::hover());
        icons::paint(ui.painter(), Icon::User, rect, TEXT_DIM);
        ui.add(
            egui::Label::new(RichText::new(&account.login).size(13.0).color(TEXT_DIM)).truncate(),
        )
        .on_hover_text(format!("Steam login: {}", account.login));
    }

    /// The SteamID64 chip and the CS2 friend code chip.
    fn id_chips(&self, ui: &mut egui::Ui, account: &Account, action: &mut Option<CardAction>) {
        self.id_chip(
            ui,
            "SteamID64",
            account.steamid64.map(|id| id.to_string()),
            action,
        );
        self.id_chip(ui, "friend code", account.friend_code(), action);
    }

    /// The width the two chips take on the line of the login (see
    /// [`Self::card_ids`]): the SteamID64 and the friend code of the
    /// account, the gaps around them included.
    fn ids_width(ui: &egui::Ui, account: &Account) -> f32 {
        let gap = ui.spacing().item_spacing.x;
        let steamid64 = account
            .steamid64
            .map_or_else(|| "—".to_string(), |id| id.to_string());
        let code = account.friend_code().unwrap_or_else(|| "—".to_string());
        gap + chip_width(ui, &steamid64) + gap + chip_width(ui, &code)
    }

    /// One SteamID as a button that copies it (the `copied` mark confirms
    /// it); `name` is only for the messages. A value that is not known is a
    /// dash.
    fn id_chip(
        &self,
        ui: &mut egui::Ui,
        name: &str,
        value: Option<String>,
        action: &mut Option<CardAction>,
    ) -> egui::Response {
        let Some(value) = value else {
            return ui
                .label(RichText::new("—").color(TEXT_DIM))
                .on_hover_text(format!(
                    "The {name} of this account is not known — the key of its entry in \
                     loginusers.vdf is not a SteamID"
                ));
        };

        let copied = self
            .copied
            .as_ref()
            .is_some_and(|(copied, at)| copied == &value && at.elapsed() < COPIED_FOR);
        let (icon, color) = if copied {
            (Icon::Check, RUNNING)
        } else {
            (Icon::Copy, TEXT)
        };
        // No frame until the pointer is on it — then the value lights up.
        let response = ui
            .add(
                egui::Button::new((
                    RichText::new(&value).monospace().color(color),
                    icons::atom(icon),
                ))
                .frame(true)
                .frame_when_inactive(false)
                .fill(ACCENT.gamma_multiply(0.16))
                .corner_radius(4),
            )
            .on_hover_text(format!("Click to copy the {name}"));
        if response.clicked() {
            ui.ctx().copy_text(value.clone());
            *action = Some(CardAction::Copied(value));
        }
        response
    }

    /// The last line of a card: `Start` at the left, then — behind an almost
    /// invisible `|` — `Low video settings` and `Open user data`, the three
    /// grouped at the left. On a line too narrow for all three, the other two
    /// move onto a line of their own below instead of running over `Start`.
    /// Returns where the start button and the other two are.
    ///
    /// Nothing can be done while a launch is running — it has to be waited
    /// for.
    fn card_buttons(
        &self,
        ui: &mut egui::Ui,
        account: &Account,
        already_running: bool,
        is_launching: bool,
        action: &mut Option<CardAction>,
    ) -> (egui::Rect, egui::Rect) {
        let account_id = account.steamid32();
        let (text, fill) = if already_running {
            ("Running", RUNNING.gamma_multiply(0.35))
        } else {
            ("Start", START)
        };
        // Do the three buttons fit on one line, with the delimiter between
        // `Start` and the other two?
        let gap = ui.spacing().item_spacing.x;
        let width = ui.available_width();
        let others =
            button_width(ui, "Low video settings") + gap + button_width(ui, "Open user data");
        let one_line =
            button_width(ui, text) + 2.0 * gap + DELIMITER_WIDTH + others <= width;

        ui.add_enabled_ui(!is_launching, |ui| {
            let mut start = egui::Rect::NOTHING;
            let mut rest = egui::Rect::NOTHING;
            ui.allocate_ui_with_layout(
                egui::vec2(width, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = LINE_GAP;
                    start = ui
                        .horizontal_top(|ui| {
                            // Start — the launch of the account.
                            let response = ui
                                .add_enabled(
                                    !already_running,
                                    Self::icon_button(
                                        Icon::Play,
                                        RichText::new(text).color(Color32::WHITE),
                                    )
                                    .fill(fill),
                                )
                                .on_hover_text(if already_running {
                                    "This account is already running"
                                } else if is_launching {
                                    "A launch is in progress, please wait…"
                                } else {
                                    "Start Steam and CS2 with this account"
                                });
                            Self::hover_glow(ui, &response);
                            if response.clicked() {
                                *action = Some(CardAction::Launch(account.clone()));
                            }
                            if one_line {
                                // The almost invisible `|`, then the others.
                                Self::delimiter(ui, &response);
                                rest = self.secondary_buttons(ui, account_id, account, action);
                            }
                            response.rect
                        })
                        .inner;
                    if !one_line {
                        rest = ui
                            .horizontal_top(|ui| {
                                self.secondary_buttons(ui, account_id, account, action)
                            })
                            .inner;
                    }
                },
            );
            (start, rest)
        })
        .inner
    }

    /// The almost invisible `|` between `Start` and the buttons after it
    /// (`after`): a thin, faint line as high as the button, a little
    /// shorter.
    fn delimiter(ui: &mut egui::Ui, after: &egui::Response) {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(DELIMITER_WIDTH, after.rect.height()),
            Sense::hover(),
        );
        let line = rect.shrink2(egui::vec2(0.0, 5.0));
        ui.painter()
            .vline(rect.center().x, line.y_range(), Stroke::new(DELIMITER_WIDTH, DELIMITER));
    }

    /// `Low video settings` and `Open user data`, one after the other.
    /// Returns where the two are.
    fn secondary_buttons(
        &self,
        ui: &mut egui::Ui,
        account_id: Option<u32>,
        account: &Account,
        action: &mut Option<CardAction>,
    ) -> egui::Rect {
        // Low video settings — written into the account's CS2 data.
        let response = ui
            .add_enabled(
                account_id.is_some(),
                Self::icon_button(Icon::MonitorDown, "Low video settings"),
            )
            .on_hover_text(if account_id.is_some() {
                "Write the low video settings (640×480, every option at its minimum)\n\
                 into the CS2 data of the account — CS2 uses them at its next start"
            } else {
                "The account has no SteamID32 — its user data folder is not known"
            });
        Self::hover_glow(ui, &response);
        if response.clicked() {
            *action = Some(CardAction::LowVideo(account.clone()));
        }
        let low = response.rect;

        // Open user data — the account's folder in Steam's userdata.
        let response = ui
            .add_enabled(
                account_id.is_some(),
                Self::icon_button(Icon::FolderOpen, "Open user data"),
            )
            .on_hover_text(if account_id.is_some() {
                "Open the account's folder in Steam\\userdata in Explorer"
            } else {
                "The account has no SteamID32 — its user data folder is not known"
            });
        Self::hover_glow(ui, &response);
        if response.clicked() {
            *action = Some(CardAction::OpenUserData(account.clone()));
        }
        low.union(response.rect)
    }

    /// The title row of the list: the name of the program, how many accounts
    /// there are and the `Reload` button at the right edge.
    fn list_header(&self, ui: &mut egui::Ui) -> Option<CardAction> {
        let mut action: Option<CardAction> = None;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), HEADER_HEIGHT),
            Layout::left_to_right(Align::Center),
            |ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Gamepad, rect, ACCENT);
                ui.add(
                    egui::Label::new(
                        RichText::new("AccountsStarter")
                            .font(self.fonts.heading(20.0))
                            .color(Color32::WHITE),
                    )
                    .truncate(),
                );
                ui.add_space(4.0);
                let count = self.steam_accounts.len();
                ui.label(
                    RichText::new(format!(
                        "{count} account{}",
                        if count == 1 { "" } else { "s" }
                    ))
                    .color(TEXT_DIM),
                );
                ui.allocate_ui_with_layout(
                    ui.available_size(),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if ui
                            .add(Self::icon_button(Icon::Reload, "Reload"))
                            .on_hover_text("Read Steam's loginusers.vdf again")
                            .clicked()
                        {
                            action = Some(CardAction::Reload);
                        }
                    },
                );
            },
        );
        action
    }

    /// The list of the accounts — the ones Steam knows from its
    /// `config\loginusers.vdf`. Returns what the user did on the cards.
    fn account_list(&self, ui: &mut egui::Ui, is_launching: bool) -> Vec<CardAction> {
        let mut actions = Vec::new();

        if let Some(action) = self.list_header(ui) {
            actions.push(action);
        }
        ui.add_space(10.0);

        if self.steam_accounts.is_empty() {
            ui.add_space(6.0);
            ui.label("No accounts found in Steam's loginusers.vdf.");
            return actions;
        }

        // Scrollable, so the pinned status bar at the bottom stays visible.
        //
        // The accounts are drawn with a read-only borrow — what the user
        // clicked is collected and carried out afterwards.
        let accounts = &self.steam_accounts;
        egui::ScrollArea::vertical()
            .max_height(f32::INFINITY)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                // A few pixels of headroom at the top of the scroll content:
                // the card's border is drawn centred on its edge, so without
                // it the first card's top line lies on the scroll area's clip
                // edge and gets cut off.
                ui.add_space(LIST_TOP_SPACE);
                for account in accounts {
                    if let Some(action) = self.account_card(ui, account, is_launching).0 {
                        actions.push(action);
                    }
                }
            });

        actions
    }

    /// Carries out what the user did on a card.
    fn apply(&mut self, action: CardAction) {
        match action {
            CardAction::Launch(account) => self.spawn_launch(account),
            CardAction::Copied(value) => self.copied = Some((value, Instant::now())),
            CardAction::Reload => {
                self.steam_accounts = crate::steam_vdf::load_steam_accounts();
                let count = self.steam_accounts.len();
                self.set_status(
                    format!("{count} account(s) read from loginusers.vdf"),
                    false,
                );
                // The avatars are read again as well.
                self.avatar_requested.clear();
                self.request_avatars();
            }
            CardAction::LowVideo(account) => self.apply_low_video(&account),
            CardAction::OpenUserData(account) => self.open_user_data(&account),
        }
    }

    /// Writes the low video settings into the CS2 user data of an account.
    fn apply_low_video(&mut self, account: &Account) {
        let name = &account.username;
        let Some(account_id) = account.steamid32() else {
            self.set_status(
                format!("'{name}' has no SteamID32 — no user data folder"),
                true,
            );
            return;
        };
        let Some(steam_dir) = crate::platform::find_steam_dir() else {
            self.set_status("Steam installation not found", true);
            return;
        };
        match crate::video::apply_low_video_settings(&steam_dir, account_id) {
            Ok(applied) => {
                let mut message = format!(
                    "Low video settings written for '{name}' (GPU: {} — VendorID {}, DeviceID {}): {} — CS2 uses them at its next start",
                    applied.gpu_name, applied.vendor_id, applied.device_id, applied.path.display()
                );
                if self.game_is_running(&account.login) {
                    // The game writes its settings back when it quits.
                    message.push_str(
                        " (CS2 of this account is running — it will overwrite them when it closes)",
                    );
                }
                self.set_status(message, false);
            }
            Err(e) => self.set_status(format!("Low video settings of '{name}' failed: {e}"), true),
        }
    }

    /// Opens the user data folder of an account in Explorer.
    ///
    /// The folder is created when it does not exist yet — Explorer cannot
    /// open what is not there.
    fn open_user_data(&mut self, account: &Account) {
        let name = &account.username;
        let Some(account_id) = account.steamid32() else {
            self.set_status(
                format!("'{name}' has no SteamID32 — no user data folder"),
                true,
            );
            return;
        };
        let Some(steam_dir) = crate::platform::find_steam_dir() else {
            self.set_status("Steam installation not found", true);
            return;
        };
        let folder = crate::video::user_data_dir(&steam_dir, account_id);
        if !folder.is_dir() {
            if let Err(e) = std::fs::create_dir_all(&folder) {
                self.set_status(format!("Could not create {}: {e}", folder.display()), true);
                return;
            }
        }
        match crate::platform::open_folder_in_explorer(&folder) {
            Ok(()) => self.set_status(format!("Opened {} in Explorer", folder.display()), false),
            Err(e) => self.set_status(e, true),
        }
    }

    // ------------------------------------------------------------------------
    // The running accounts.
    // ------------------------------------------------------------------------

    /// Refreshes the list of running accounts.
    ///
    /// The list is only rebuilt every second — reading the owner of every
    /// Steam/CS2 process is not free.
    fn refresh_running(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_refresh) < RUNNING_REFRESH_INTERVAL {
            return;
        }
        self.last_refresh = now;
        let running = crate::procs::running_instances();
        crate::logging::debug(format!(
            "running accounts: {}",
            running
                .iter()
                .map(|i| i.login.clone())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        self.running = running;
    }

    /// The account of a running instance — looked up in the accounts, so the
    /// nickname and the avatar are the ones the user knows.
    fn account_of(&self, login: &str) -> Option<&Account> {
        self.steam_accounts
            .iter()
            .find(|account| account.login.eq_ignore_ascii_case(login))
    }

    /// Stops a running account and — if `restart` is set — starts it again.
    fn stop_running(&mut self, instance: RunningInstance, restart: bool) {
        let login = instance.login.clone();
        let killed = crate::procs::stop_instance(&instance);
        let name = self
            .account_of(&login)
            .map_or(login.as_str(), |account| account.username.as_str());
        self.set_status(
            format!("Stopped '{name}' ({killed} process(es) killed)"),
            false,
        );
        crate::logging::info(format!(
            "stopped '{login}': {killed} process(es) killed (restart={restart})"
        ));

        // The list of running accounts is stale now.
        self.running = crate::procs::running_instances();

        if restart {
            // Start the account again — the account is looked up in the list
            // so the username is the one the user knows.
            let account = self.account_of(&login).cloned().unwrap_or_else(|| Account {
                login: login.clone(),
                username: login.clone(),
                steamid64: None,
            });
            self.spawn_launch(account);
        }
    }

    /// The right panel: the accounts that are currently running.
    ///
    /// Every running account gets a `stop` button (kills `cs2.exe` and then
    /// `steam.exe`) and a `restart` button (kills them and starts the
    /// account again).
    fn running_panel(&mut self, ui: &mut egui::Ui, is_launching: bool) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::Label::new(
                    RichText::new("Running")
                        .font(self.fonts.heading(18.0))
                        .color(Color32::WHITE),
                )
                .truncate(),
            );
            ui.label(RichText::new(self.running.len().to_string()).color(TEXT_DIM));
        });
        ui.add_space(8.0);

        if self.running.is_empty() {
            ui.label(
                RichText::new("Nothing running.\nStart an account on the left.").color(TEXT_DIM),
            );
            return;
        }

        // The actions are collected first and executed afterwards, so the
        // panel does not have to be modified while it is drawn.
        let mut stop: Option<RunningInstance> = None;
        let mut restart: Option<RunningInstance> = None;

        for instance in self.running.clone() {
            let account = self.account_of(&instance.login);
            let name = account.map_or(instance.login.as_str(), |a| a.username.as_str());
            let state = if instance.game_running() {
                "CS2 + Steam"
            } else {
                "Steam"
            };

            let mut card = egui::Frame::NONE
                .inner_margin(Margin::same(10))
                .corner_radius(6)
                .fill(CARD)
                .stroke(Stroke::new(1.0, RUNNING.gamma_multiply(0.6)))
                .begin(ui);
            {
                let ui = &mut card.content_ui;
                ui.set_width(ui.available_width());
                // The avatar (small) on the left, the name and the state.
                let left = ui.cursor().min.x;
                let text = ui
                    .horizontal(|ui| {
                        ui.add_space(SMALL_AVATAR + 10.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 0.0),
                            Layout::top_down(Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(name).font(self.fonts.nickname(14.0)),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(format!("Windows user: {}", instance.user_name));
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    let (rect, _) = ui
                                        .allocate_exact_size(egui::vec2(7.0, 7.0), Sense::hover());
                                    ui.painter().circle_filled(rect.center(), 3.5, RUNNING);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(state).size(12.0).color(TEXT_DIM),
                                        )
                                        .truncate(),
                                    );
                                });
                            },
                        )
                        .response
                        .rect
                    })
                    .inner;
                let rect = egui::Rect::from_center_size(
                    egui::pos2(left + SMALL_AVATAR / 2.0, text.center().y),
                    egui::vec2(SMALL_AVATAR, SMALL_AVATAR),
                );
                ui.allocate_rect(rect, Sense::hover());
                match account {
                    Some(account) => self.avatar(ui, account, rect),
                    None => {
                        ui.painter().rect_filled(rect, 8, CARD_STROKE);
                    }
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!is_launching, |ui| {
                        let response = ui
                            .add(
                                Self::icon_button(
                                    Icon::Stop,
                                    RichText::new("Stop").color(Color32::WHITE),
                                )
                                .fill(STOP),
                            )
                            .on_hover_text("Kill cs2.exe and steam.exe");
                        Self::hover_glow(ui, &response);
                        if response.clicked() {
                            stop = Some(instance.clone());
                        }
                        let response = ui
                            .add(Self::icon_button(Icon::Restart, "Restart"))
                            .on_hover_text("Kill cs2.exe and steam.exe, then start again");
                        Self::hover_glow(ui, &response);
                        if response.clicked() {
                            restart = Some(instance.clone());
                        }
                    });
                });
            }
            card.allocate_space(ui);
            card.paint(ui);
            ui.add_space(8.0);
        }

        if let Some(instance) = stop {
            self.stop_running(instance, false);
        }
        if let Some(instance) = restart {
            self.stop_running(instance, true);
        }
    }

    // ------------------------------------------------------------------------
    // The status bar.
    // ------------------------------------------------------------------------

    /// The text of the status bar while nothing is launched: a message of
    /// the launch thread (e.g. the Steam window was closed), the last thing
    /// that was done, or simply `Idle`. The flags tell a warning and an error.
    fn idle_text(&self, notice: &str) -> (String, bool, bool) {
        if !notice.is_empty() {
            return (notice.to_string(), true, false);
        }
        if !self.status.is_empty() {
            return (self.status.clone(), false, self.status_is_error);
        }
        ("Idle".to_string(), false, false)
    }

    /// The status bar, pinned to the bottom edge of the window.
    ///
    /// While a launch runs it shows the progress — a slim bar and the
    /// account — otherwise the status message. The bar fills the whole
    /// available area of the panel, so it can never overflow past the bottom
    /// edge of the window.
    ///
    /// Returns the rect the bar was drawn in.
    fn progress_panel(&self, ui: &mut egui::Ui, state: &LaunchProgress) -> egui::Rect {
        let visuals = ui.visuals().clone();

        let (rect, _response) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        // The strip and the line that separates it from the list above.
        ui.painter().rect_filled(rect, 0, BG);
        ui.painter().hline(
            rect.x_range(),
            rect.top(),
            visuals.widgets.noninteractive.bg_stroke,
        );

        // What it says.
        let (text, color) = if state.running {
            (caption_for(state), visuals.strong_text_color())
        } else {
            let (text, warn, error) = self.idle_text(&state.notice);
            let color = if warn {
                WARN
            } else if error {
                ERROR
            } else if text == "Idle" {
                visuals.weak_text_color()
            } else {
                TEXT
            };
            (text, color)
        };

        let mut x = rect.left() + 14.0;
        if state.running {
            // The progress: a slim bar.
            let bar = egui::Rect::from_min_size(
                egui::pos2(x, rect.center().y - 3.0),
                egui::vec2(160.0, 6.0),
            );
            ui.painter().rect_filled(bar, 3, visuals.extreme_bg_color);
            let progress = state.progress.clamp(0.0, 1.0);
            if progress > 0.0 {
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        bar.min,
                        egui::vec2(bar.width() * progress, bar.height()),
                    ),
                    3,
                    ACCENT,
                );
            }
            x = bar.right() + 14.0;
        }

        let galley = ui
            .painter()
            .layout_no_wrap(text, egui::FontId::proportional(13.0), color);
        let text_pos = egui::pos2(x, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(text_pos, galley, color);

        rect
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The avatars are asked for once, at the first frame.
        if self.avatar_requested.is_empty() {
            self.request_avatars();
        }

        let (is_launching, progress, account, notice) = {
            let state = self.launch.lock().unwrap();
            (
                state.running,
                state.progress,
                state.account.clone(),
                state.notice.clone(),
            )
        };

        // Refresh the list of running accounts from time to time, so a Steam
        // that was closed by hand disappears from the list.
        self.refresh_running();

        // The avatars the loader thread handed over.
        self.collect_avatars();

        // The `copied` mark goes away on its own.
        if let Some((_, at)) = &self.copied {
            let elapsed = at.elapsed();
            if elapsed >= COPIED_FOR {
                self.copied = None;
            } else {
                self.ctx.request_repaint_after(COPIED_FOR - elapsed);
            }
        }

        // The status bar is a *bottom* panel, so it is pinned to the bottom
        // edge of the window and stays on top of the (scrolling) account list.
        // Note: panels must be added top-level, CentralPanel last.
        status_panel(ui, |ui| {
            self.progress_panel(
                ui,
                &LaunchProgress {
                    running: is_launching,
                    account,
                    progress,
                    notice: notice.clone(),
                },
            );
        });

        // The right panel with the accounts that are currently running.
        egui::Panel::right("running_accounts")
            .exact_size(RUNNING_PANEL_WIDTH)
            .resizable(false)
            .frame(egui::Frame::NONE.inner_margin(Margin::symmetric(10, 10)))
            .show(ui, |ui| {
                self.running_panel(ui, is_launching);
            });

        let actions = egui::CentralPanel::default()
            .show(ui, |ui| {
                ui.add_space(4.0);
                self.account_list(ui, is_launching)
            })
            .inner;

        // What the user clicked — after the list is drawn.
        for action in actions {
            self.apply(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first card is drawn a few pixels below the top of the scroll area
    /// — its (running) border lies inside the clip rect instead of being cut
    /// in half by it.
    #[test]
    fn first_card_border_is_inside_the_scroll_clip() {
        let mut app = test_app(vec![account("first", "One", 1), account("second", "Two", 2)]);
        app.running = vec![crate::procs::RunningInstance {
            user_name: "b_first".to_string(),
            login: "first".to_string(),
            cs2_pids: Vec::new(),
            steam_pids: vec![1],
        }];
        let ctx = app.ctx.clone();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(940.0, 640.0),
                )),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    app.account_list(ui, false);
                });
            },
        );

        // Collect the card frames (their 1px borders are RUNNING / CARD_STROKE)
        // together with the clip rectangles applied to them, from top to
        // bottom.
        let mut cards: Vec<(egui::Rect, egui::Rect)> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape)
                    if shape.stroke.color == RUNNING || shape.stroke.color == CARD_STROKE =>
                {
                    Some((shape.rect, clipped.clip_rect))
                }
                _ => None,
            })
            .collect();
        cards.sort_by(|a, b| a.0.top().total_cmp(&b.0.top()));
        assert_eq!(cards.len(), 2, "two card frames drawn: {cards:?}");

        let (first, clip) = cards[0];
        assert_eq!(
            first.width(),
            cards[1].0.width(),
            "both cards have the same width"
        );
        assert!(
            first.top() >= clip.top() + 1.0 && first.bottom() <= clip.bottom(),
            "the border of the first card must lie inside the clip rect: card {first:?}, clip {clip:?}"
        );
        // The border is drawn where the card is allocated: the gap between
        // the borders is the item spacing, not smaller (nothing overlaps).
        let gap = cards[1].0.top() - first.bottom();
        assert!(
            (gap - 10.0).abs() < 0.6,
            "gap between card borders is {gap}, expected the item spacing (10)"
        );
        output.drop_without_applying_deltas();
    }

    /// Runs one frame of `add_contents` on a test window of the given size.
    ///
    /// There is no renderer in a test, so the textures of the frame (the font
    /// atlas) are dropped without being applied.
    fn run_frame(size: egui::Vec2, mut add_contents: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size)),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| add_contents(ui));
        output.drop_without_applying_deltas();
    }

    /// A test app with the given accounts, nothing running.
    fn test_app(accounts: Vec<Account>) -> App {
        let mut app = App::new(egui::Context::default(), Fonts::default());
        app.steam_accounts = accounts;
        app.running = Vec::new();
        app
    }

    fn account(login: &str, username: &str, steamid64: u64) -> Account {
        Account {
            login: login.to_string(),
            username: username.to_string(),
            steamid64: Some(steamid64),
        }
    }

    /// When the launch was stopped because the user closed the Steam window,
    /// the status bar must show that message instead of "Idle".
    #[test]
    fn notice_is_shown_in_the_progress_bar() {
        let state = LaunchProgress {
            running: false,
            account: String::new(),
            progress: 0.0,
            notice: "Steam closed — CS2 wait stopped".to_string(),
        };
        let app = test_app(Vec::new());
        let (text, warn, _) = app.idle_text(&state.notice);
        // The bar itself is idle again — the notice is the status text.
        assert_eq!(caption_for(&state), "Idle");
        assert_eq!(text, "Steam closed — CS2 wait stopped");
        assert!(warn, "the notice is a warning");
    }

    /// While a launch is running, the account is shown — and the notice of a
    /// previous launch does not distract from it.
    #[test]
    fn a_running_launch_shows_the_account() {
        let state = LaunchProgress {
            running: true,
            account: "testlogin".to_string(),
            progress: 0.5,
            notice: "Steam closed — CS2 wait stopped".to_string(),
        };
        assert_eq!(caption_for(&state), "Launching testlogin…");

        // Without a launch and without a notice the bar is idle.
        let idle = LaunchProgress {
            running: false,
            account: String::new(),
            progress: 0.0,
            notice: String::new(),
        };
        assert_eq!(caption_for(&idle), "Idle");
        let app = test_app(Vec::new());
        assert_eq!(app.idle_text(&idle.notice).0, "Idle");
    }

    /// What was done last is shown in the status bar — an error in the error
    /// colour, a notice in front of it.
    #[test]
    fn the_status_bar_shows_the_last_message() {
        let mut app = test_app(Vec::new());
        app.set_status("Stopped 'One' (2 process(es) killed)", false);
        let (text, warn, error) = app.idle_text("");
        assert_eq!(text, "Stopped 'One' (2 process(es) killed)");
        assert!(!warn && !error, "a normal message");

        app.set_status("Steam installation not found", true);
        let (_, _, error) = app.idle_text("");
        assert!(error, "an error is marked as one");

        // A notice of the launch thread comes first.
        let (text, _, _) = app.idle_text("Steam closed — CS2 wait stopped");
        assert_eq!(text, "Steam closed — CS2 wait stopped");
    }

    /// An account that is already running must not be started a second time.
    ///
    /// The second start fails (the profile of the user is already loaded),
    /// so the start button of a running account is disabled.
    #[test]
    fn a_running_account_cannot_be_started_again() {
        let mut app = test_app(vec![account("first", "One", 1)]);

        // Nothing is running yet.
        assert!(!app.is_running("first"));
        assert!(!app.game_is_running("first"));

        // Now the account is running (its Steam is still open).
        app.running = vec![RunningInstance {
            user_name: "b_first".to_string(),
            login: "first".to_string(),
            cs2_pids: vec![1234],
            steam_pids: vec![5678],
        }];
        assert!(app.is_running("first"));
        assert!(app.game_is_running("first"));
        // The comparison ignores the case.
        assert!(app.is_running("FIRST"));
        // Another account is not affected.
        assert!(!app.is_running("second"));
        // It is found in the accounts (for its nickname and avatar).
        assert_eq!(
            app.account_of("FIRST").map(|a| a.username.as_str()),
            Some("One")
        );
        assert!(app.account_of("nobody").is_none());
    }

    /// The colour of the avatar that stands in for a picture is picked by
    /// the SteamID: the same account keeps its colour, a broken ID gets the
    /// first one.
    #[test]
    fn the_avatar_color_follows_the_steam_id() {
        assert_eq!(avatar_color(Some(7)), avatar_color(Some(7)));
        assert_eq!(avatar_color(Some(0)), avatar_color(Some(10)));
        assert_eq!(avatar_color(None), avatar_color(Some(0)));
        assert_ne!(avatar_color(Some(1)), avatar_color(Some(2)));
        assert_eq!(avatar_color(Some(3)), AVATAR_COLORS[3]);
    }

    /// A click on an ID chip copies its value to the clipboard; the chip
    /// width follows its digits and is as wide as [`chip_width`] says.
    #[test]
    fn id_chips_are_as_measured_and_copy_on_click() {
        // Draws the two chips; returns the frame and where they are.
        fn draw(
            app: &mut App,
            action: &mut Option<CardAction>,
            input: egui::RawInput,
        ) -> (egui::FullOutput, egui::Rect, egui::Rect, f32, f32) {
            let ctx = app.ctx.clone();
            let (mut chip64, mut chip_code) = (egui::Rect::NOTHING, egui::Rect::NOTHING);
            let (mut said64, mut said_code) = (0.0, 0.0);
            let output = ctx.run_ui(input, |ui| {
                let long = "76561198887190131".to_string();
                let code = "S7NZR-MGNQ".to_string();
                said64 = chip_width(ui, &long);
                said_code = chip_width(ui, &code);
                chip64 = app.id_chip(ui, "SteamID64", Some(long), action).rect;
                chip_code = app
                    .id_chip(ui, "friend code", Some(code), action)
                    .rect;
            });
            (output, chip64, chip_code, said64, said_code)
        }

        let mut app = test_app(Vec::new());
        let mut action: Option<CardAction> = None;

        let (first, chip64, chip_code, said64, said_code) =
            draw(&mut app, &mut action, egui::RawInput::default());
        assert!(
            chip64.width() > chip_code.width(),
            "17 digits are wider than a 10-sign code"
        );
        assert!(chip64.width() > chip64.height());
        // The measure that the layout of the login line relies on is right.
        assert!(
            (chip64.width() - said64).abs() < 0.6,
            "{chip64:?} vs {said64}"
        );
        assert!(
            (chip_code.width() - said_code).abs() < 0.6,
            "{chip_code:?} vs {said_code}"
        );
        assert!(action.is_none(), "nothing was clicked");
        first.drop_without_applying_deltas();

        // The pointer goes onto the friend code chip, presses and releases.
        let button = |pressed| egui::Event::PointerButton {
            pos: chip_code.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (second, _, _, _, _) = draw(
            &mut app,
            &mut action,
            egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(chip_code.center()),
                    button(true),
                    button(false),
                ],
                ..Default::default()
            },
        );
        let copied = second.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(value) if value == "S7NZR-MGNQ")
        });
        assert!(copied, "the friend code went to the clipboard");
        second.drop_without_applying_deltas();
        assert!(
            matches!(&action, Some(CardAction::Copied(value)) if value == "S7NZR-MGNQ")
        );
    }

    /// The status bar must sit at the very bottom of the window, no matter
    /// how many accounts are listed — it is a bottom panel, so it is never
    /// pushed out of view by the (scrolling) account list.
    #[test]
    fn progress_bar_is_pinned_to_the_bottom() {
        let app = test_app(Vec::new());

        let mut bar_rect: Option<egui::Rect> = None;
        run_frame(egui::vec2(520.0, 420.0), |root| {
            status_panel(root, |ui| {
                bar_rect = Some(app.progress_panel(
                    ui,
                    &LaunchProgress {
                        running: true,
                        account: "testlogin".to_string(),
                        progress: 0.5,
                        notice: String::new(),
                    },
                ));
            });
        });
        let bar = bar_rect.expect("the progress bar should have been drawn");
        assert_bottom_bar(bar, "the bar must be pinned to the bottom edge");
    }

    /// With a long list of accounts the status bar must still be visible at
    /// the bottom of the window (the account list scrolls, the bar does not).
    #[test]
    fn progress_bar_stays_visible_with_many_accounts() {
        // 50 accounts.
        let app = test_app(
            (0..50)
                .map(|i| account(&format!("login{i}"), &format!("user{i}"), 1000 + i))
                .collect(),
        );

        let mut bar_rect: Option<egui::Rect> = None;
        run_frame(egui::vec2(520.0, 420.0), |root| {
            status_panel(root, |ui| {
                bar_rect = Some(app.progress_panel(
                    ui,
                    &LaunchProgress {
                        running: true,
                        account: "login1".to_string(),
                        progress: 0.5,
                        notice: String::new(),
                    },
                ));
            });

            // The account list goes into the central panel, above the bar.
            egui::CentralPanel::default().show(root, |ui| {
                app.account_list(ui, true);
            });
        });
        let bar = bar_rect.expect("the progress bar should have been drawn");
        assert_bottom_bar(
            bar,
            "the bar must stay pinned to the bottom even with 50 accounts",
        );
    }

    fn assert_bottom_bar(bar: egui::Rect, what: &str) {
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(520.0, 420.0));
        assert!(
            bar.bottom() <= screen.bottom() + 0.5,
            "{what} (bar {bar:?}, screen {screen:?})"
        );
        // The bar is the last thing in the bottom panel, so it has to be
        // within a few pixels of the bottom edge of the window.
        assert!(
            screen.bottom() - bar.bottom() < 40.0,
            "{what} (bar {bar:?}, screen {screen:?})"
        );
    }

    /// Every account gets a card of its own: one below the other, each as
    /// wide as the list.
    #[test]
    fn every_account_gets_a_card() {
        let app = test_app(vec![
            account("first", "One", 1),
            account("second", "Two", 2),
            account("third", "Three", 3),
        ]);

        let mut rects: Vec<egui::Rect> = Vec::new();
        run_frame(egui::vec2(760.0, 600.0), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                for account in &app.steam_accounts {
                    let (_, rect) = app.account_card(ui, account, false);
                    ui.add_space(10.0);
                    rects.push(rect);
                }
            });
        });

        assert_eq!(rects.len(), 3, "one card per account");
        // One below the other…
        assert!(rects[0].bottom() < rects[1].top(), "{rects:?}");
        assert!(rects[1].bottom() < rects[2].top(), "{rects:?}");
        // …and all of them as wide as the list.
        for pair in rects.windows(2) {
            assert!((pair[0].left() - pair[1].left()).abs() < 0.5, "{rects:?}");
            assert!((pair[0].right() - pair[1].right()).abs() < 0.5, "{rects:?}");
        }
        assert!(
            rects[0].width() > 600.0,
            "the cards fill the width of the list: {rects:?}"
        );
    }

    /// A card is one row as high as the avatar: the three lines next to the
    /// avatar fit into its height, in the look of the app (its fonts).
    #[test]
    fn a_card_is_one_row_as_high_as_the_avatar() {
        let ctx = egui::Context::default();
        let fonts = install_fonts(&ctx);
        install_style(&ctx, &fonts);
        let mut app = App::new(ctx.clone(), fonts);
        app.steam_accounts = vec![
            account("hilparkwink_erica", "Mr. Potter", 76561199060152491),
            account("hues0nh0xdk", "h34p", 76561198887190131),
        ];

        let mut cards: Vec<egui::Rect> = Vec::new();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(760.0, 600.0),
                )),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    for account in &app.steam_accounts {
                        let (_, rect) = app.account_card(ui, account, false);
                        ui.add_space(10.0);
                        cards.push(rect);
                    }
                });
            },
        );
        output.drop_without_applying_deltas();

        let row = AVATAR_SIZE + 2.0 * CARD_PADDING as f32;
        for card in &cards {
            assert!(
                (card.height() - row).abs() <= 2.0,
                "the card is as high as the avatar ({row}): {card:?}"
            );
            assert!(card.width() > 600.0, "the card fills the list: {card:?}");
        }
    }

    /// The buttons of a card are grouped at the left of their line: `Start`,
    /// an almost invisible `|`, then the other two right behind it. On a line
    /// too narrow for all three, the other two move to a line of their own
    /// below instead of running over `Start`.
    #[test]
    fn start_and_the_others_are_grouped_at_the_left() {
        let app = test_app(vec![account("first", "One", 1)]);
        // Draws the buttons on a line `width` wide: the line, the start
        // button, the other two, the width the measure announced for the
        // start button, and the gap of the row.
        fn buttons_in(app: &App, width: f32) -> (egui::Rect, egui::Rect, egui::Rect, f32, f32) {
            let mut seen = (
                egui::Rect::NOTHING,
                egui::Rect::NOTHING,
                egui::Rect::NOTHING,
                0.0,
                0.0,
            );
            run_frame(egui::vec2(760.0, 600.0), |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    seen.0 = ui
                        .allocate_ui_with_layout(
                            egui::vec2(width, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                seen.3 = button_width(ui, "Start");
                                seen.4 = ui.spacing().item_spacing.x;
                                let (start, others) = app.card_buttons(
                                    ui,
                                    &app.steam_accounts[0],
                                    false,
                                    false,
                                    &mut None,
                                );
                                (seen.1, seen.2) = (start, others);
                            },
                        )
                        .response
                        .rect;
                });
            });
            seen
        }

        // Wide enough for the three: the others stand right behind `Start`,
        // with the gap, the delimiter and the gap between them.
        let (line, start, others, said, gap) = buttons_in(&app, 600.0);
        assert!(
            (start.left() - line.left()).abs() < 0.5,
            "{start:?} in {line:?}"
        );
        let between = others.left() - start.right();
        let expected = 2.0 * gap + DELIMITER_WIDTH;
        assert!(
            (between - expected).abs() < 1.0,
            "{between} behind {start:?}, expected {expected}"
        );
        assert!(
            start.right() < others.left(),
            "the buttons must not overlap"
        );
        assert!((start.top() - others.top()).abs() < 0.5, "on the same line");
        // The measure the layout relies on is right.
        assert!((start.width() - said).abs() < 0.6, "{start:?} vs {said}");
        let both = others.width();

        // Too narrow for the three — the two others alone still fit: they
        // go to the line below, at the left.
        let (line, start, others, _, _) = buttons_in(&app, both + 6.0);
        assert!(
            (start.left() - line.left()).abs() < 0.5,
            "{start:?} in {line:?}"
        );
        assert!(
            (others.left() - line.left()).abs() < 1.0,
            "at the left below: {others:?} in {line:?}"
        );
        assert!(
            others.top() >= start.bottom(),
            "below: {others:?} vs {start:?}"
        );
    }
}
