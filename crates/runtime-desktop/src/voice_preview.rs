//! Interactive voice previews for member names and message headers. The drawing
//! cache owns each preview. The input dispatcher hit-tests painted speaker
//! bounds.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashMap,
   ffi::c_void,
   process::{
      Child,
      Command,
      Stdio,
   },
   sync::{
      Arc,
      OnceLock,
      Weak,
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_runtime::VoicePreview;
#[cfg(any(x86_desktop, target_os = "macos", test))]
use phoenix_sigs::locate::gpui::POINTER_INPUT;

use crate::{
   gpui::{
      self,
      RawDiv,
      RcFnVtbl,
      gpui_px,
   },
   headers::NameRow,
   mana_theme::{
      color_to_hsla,
      sunbird_palette,
   },
   modal,
};

const WIDTH: f32 = 234.0;
const HEIGHT: f32 = 94.0;
// Decoration invalidation can run on a worker. Only the UI thread owns
// geometry.
static VISIBLE: AtomicU64 = AtomicU64::new(0);

pub fn invalidate(user: Option<u64>) {
   let visible = VISIBLE.load(Ordering::Relaxed);
   if visible != 0 && user.is_none_or(|id| id == visible) {
      modal::refresh_overlays();
   }
}

static PRESS: RcFnVtbl = RcFnVtbl::zst(on_press as *const c_void);

fn dispatch_ready() -> bool {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   {
      crate::gpui_shortcuts::ready()
   }
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   {
      false
   }
}

pub fn wanted() -> bool {
   dispatch_ready()
      && (phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::MemberName)
         || phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::AuthorName))
      && modal::hooked()
      && crate::elements::supported()
}

// Rows can be recycled independently of their cached author.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
   Direct,
   Member,
   Profile,
   Message(u64),
}

impl Row {
   const fn place(self) -> crate::members::Place {
      match self {
         Self::Direct | Self::Member | Self::Profile => crate::members::Place::Members,
         Self::Message(_) => crate::members::Place::Headers,
      }
   }
}

struct Icon {
   row:     Row,
   preview: Weak<VoicePreview>,
   touched: u64,
   window:  usize,
   bounds:  Option<[f32; 4]>,
}

#[derive(Clone, Copy)]
struct Candidate {
   decorator: u64,
   window:    usize,
   user:      u64,
   row:       Row,
   point:     [f32; 2],
}

thread_local! {
   // Direct listeners live as long as their preview, independently of
   // message traffic in the bounded paint registry.
   static DIRECT: RefCell<HashMap<u64, Weak<VoicePreview>>> = RefCell::default();
   static ICONS: RefCell<HashMap<u64, Icon>> = RefCell::default();
   // A virtual list can discard a row without painting the old location.
   // Confirm a prospective hit with one fresh render before opening the card.
   static CANDIDATE: Cell<Option<Candidate>> = const { Cell::new(None) };
   static CLOCK: Cell<u64> = const { Cell::new(0) };
}

// Both node and GPUI SVG builders copy paths up to 23 bytes inline.
// The asset loader resolves the icon independently of the transient hit
// target. A cached leaf therefore retains its own shape and original tint.
const MAX_TARGETS: usize = 1024;
static ASSETS: std::sync::RwLock<Vec<&'static str>> = std::sync::RwLock::new(Vec::new());

pub fn asset(path: &str) -> Option<&'static str> {
   let rest = path.strip_prefix("sv/")?;
   if rest.len() != 20 || !rest.bytes().all(|c| c.is_ascii_hexdigit()) {
      return None;
   }
   let slot = usize::from_str_radix(&rest[..4], 16).ok()?;
   ASSETS.read().ok()?.get(slot).copied()
}

// Test the two native builders independently. The first alias lives for
// the process lifetime. Only pass temporary strings once the builder has
// demonstrably copied the entire alias into an inline SmolStr.
pub struct Paths {
   feature: &'static str,
   probe:   OnceLock<String>,
   inline:  OnceLock<bool>,
}

pub static NODE: Paths = Paths::new("voice_preview_node");
pub static GPUI: Paths = Paths::new("voice_preview_gpui");

impl Paths {
   const fn new(feature: &'static str) -> Self {
      Self {
         feature,
         probe: OnceLock::new(),
         inline: OnceLock::new(),
      }
   }

   pub fn path(
      &'static self,
      preview: &Arc<VoicePreview>,
      row: NameRow,
      original: &'static str,
   ) -> Option<std::borrow::Cow<'static, str>> {
      if !wanted() || self.inline.get() == Some(&false) {
         return None;
      }
      let row = match row {
         NameRow::Message(id) => Row::Message(id),
         NameRow::Member => Row::Member,
         NameRow::Profile => Row::Profile,
      };
      let path = alias(preview, row, original)?;
      if self.inline.get() == Some(&true) {
         return Some(std::borrow::Cow::Owned(path));
      }
      self.probe.set(path).ok()?;
      Some(std::borrow::Cow::Borrowed(self.probe.get()?))
   }

   pub fn check(&self, path: &str, address: usize, size: usize) {
      use crate::os::{
         DesktopOs,
         Os,
      };
      if self.inline.get().is_some() || self.probe.get().is_none_or(|probe| probe != path) {
         return;
      }
      let copied = Os::read_memory(address, size).is_some_and(|bytes| {
         bytes
            .windows(24)
            .any(|s| s[0] == 23 && &s[1..] == path.as_bytes())
      });
      if self.inline.set(copied).is_ok() && !copied {
         crate::health::record(
            self.feature,
            crate::health::Kind::Feature,
            Err(
               "SVG builder did not copy the path inline, voice previews disabled for this builder"
                  .to_owned(),
            ),
         );
      }
   }
}

fn alias(preview: &Arc<VoicePreview>, row: Row, original: &'static str) -> Option<String> {
   // Only paths already interned in the bounded plugin icon store reach here.
   let mut assets = ASSETS.write().ok()?;
   let slot = assets
      .iter()
      .position(|&path| path == original)
      .unwrap_or_else(|| {
         assets.push(original);
         assets.len() - 1
      });
   drop(assets);
   let key = register(preview, row);
   Some(format!("sv/{slot:04x}{key:016x}"))
}

fn tick() -> u64 {
   CLOCK.set(CLOCK.get().wrapping_add(1));
   CLOCK.get()
}

fn register(preview: &Arc<VoicePreview>, row: Row) -> u64 {
   ICONS.with_borrow_mut(|icons| {
      let weak = Arc::downgrade(preview);
      let touched = tick();
      if let Some((&key, item)) = icons
         .iter_mut()
         .find(|(_, item)| item.row == row && item.preview.ptr_eq(&weak))
      {
         item.touched = touched;
         return key;
      }
      if icons.len() >= MAX_TARGETS {
         icons.retain(|_, icon| icon.preview.strong_count() != 0);
         if icons.len() >= MAX_TARGETS
            && let Some((&oldest, _)) = icons.iter().min_by_key(|(_, icon)| icon.touched)
         {
            icons.remove(&oldest);
         }
      }
      icons.insert(touched, Icon {
         row,
         preview: weak,
         touched,
         window: 0,
         bounds: None,
      });
      touched
   })
}

// Unlike static member nodes, DM rows expose a live Div hitbox. Use it
// directly so a cached row need not paint again to confirm a hover.
static MOVES: OnceLock<phoenix_sigs::locate::scroll::MouseMove> = OnceLock::new();
static MOVE: RcFnVtbl = RcFnVtbl::zst(on_move as *const c_void);

pub fn install(moves: phoenix_sigs::locate::scroll::MouseMove) {
   let _ = MOVES.set(moves);
}

fn register_direct(preview: &Arc<VoicePreview>) -> u64 {
   DIRECT.with_borrow_mut(|targets| {
      targets.retain(|_, weak| weak.strong_count() != 0);
      let weak = Arc::downgrade(preview);
      if let Some((&key, _)) = targets.iter().find(|(_, item)| item.ptr_eq(&weak)) {
         return key;
      }
      let key = tick();
      targets.insert(key, weak);
      key
   })
}

pub fn attach(div: &mut RawDiv, preview: &Arc<VoicePreview>) -> bool {
   let Some(moves) = MOVES.get().filter(|_| modal::hooked() && dispatch_ready()) else {
      return false;
   };
   let Some(interactivity) = modal::interactivity(div) else {
      return false;
   };
   // SAFETY: the move locator validated this vector offset in Interactivity.
   let listeners = unsafe { interactivity.add(moves.listeners) };
   if !gpui::holds_listeners(listeners) {
      return false;
   }
   let key = register_direct(preview);
   // SAFETY: Discord pushes into its live listener vector. The zero-sized
   // callback carries a registry key that is never dereferenced.
   unsafe {
      gpui::push_listener(
         moves.push,
         listeners.cast(),
         key as *mut u8,
         &raw const MOVE,
      );
   }
   true
}

unsafe fn on_move(
   data: *const u8,
   event: *const u8,
   phase: u8,
   hitbox: *const u8,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      let Some(moves) = MOVES.get().filter(|_| phase == modal::PHASE_CAPTURE) else {
         return;
      };
      // SAFETY: GPUI supplies the live MouseMoveEvent and Hitbox. Their
      // offsets come from the same locator as the listener vector.
      let (point, rect) = unsafe {
         (
            event
               .add(moves.position)
               .cast::<[f32; 2]>()
               .read_unaligned(),
            hitbox
               .add(moves.hitbox_bounds)
               .cast::<[f32; 4]>()
               .read_unaligned(),
         )
      };
      if inside(rect, point) && modal::hovered(hitbox.cast(), window) {
         direct_hover(data as u64, window as usize, rect);
      }
   });
}

fn direct_hover(key: u64, window: usize, rect: [f32; 4]) {
   let Some(card) = DIRECT.with_borrow(|targets| targets.get(&key)?.upgrade()) else {
      return;
   };
   let open = Open::new(window, card.user, card.decorator, Row::Direct, rect);
   CANDIDATE.set(None);
   if OPEN.replace(Some(open)) != Some(open) {
      modal::refresh_overlays();
   }
}

pub fn has_targets() -> bool {
   ICONS.with_borrow(|icons| !icons.is_empty())
}

pub fn paint(window: usize, path: &[u8], rect: [f32; 4]) {
   if path.len() != 23 || !path.starts_with(b"sv/") {
      return;
   }
   let Some(key) = std::str::from_utf8(&path[7..])
      .ok()
      .and_then(|s| u64::from_str_radix(s, 16).ok())
   else {
      return;
   };
   let Some((user, decorator, row)) = ICONS.with_borrow_mut(|icons| {
      let icon = icons.get_mut(&key)?;
      let preview = icon.preview.upgrade()?;
      icon.window = window;
      icon.bounds = Some(rect);
      icon.touched = tick();
      Some((preview.user, preview.decorator, icon.row))
   }) else {
      return;
   };
   if let Some(hit) = CANDIDATE.get()
      && hit.window == window
      && hit.user == user
      && hit.decorator == decorator
      && hit.row == row
      && inside(rect, hit.point)
   {
      CANDIDATE.set(None);
      OPEN.set(Some(Open::new(window, user, decorator, row, rect)));
      modal::refresh_overlays();
   }
   if OPEN.get().is_some_and(|open| {
      open.user == user
         && open.decorator == decorator
         && open.row == row
         && open.window == window
         && open
            .anchor
            .iter()
            .zip(rect)
            .any(|(x, y)| (x - y).abs() > 0.5)
   }) {
      close();
   }
}

#[derive(Clone, Copy, PartialEq)]
struct Open {
   decorator: u64,
   row:       Row,
   window:    usize,
   user:      u64,
   anchor:    [f32; 4],
   at:        [f32; 2],
}

impl Open {
   fn for_window(window: usize) -> Option<Self> {
      OPEN.get().filter(|open| open.window == window)
   }

   fn new(window_id: usize, user: u64, decorator: u64, row: Row, anchor: [f32; 4]) -> Self {
      let [left, top, width, height] = anchor;
      let (window, _) = crate::floating_panels::window_size().unwrap_or((left + width, top));
      let x = (left + width / 2.0 - WIDTH / 2.0).clamp(0.0, (window - WIDTH - 6.0).max(0.0));
      let y = if top >= HEIGHT {
         top - HEIGHT
      } else {
         top + height
      };
      Self {
         row,
         window: window_id,
         decorator,
         user,
         anchor,
         at: [x, y],
      }
   }

   #[cfg(any(x86_desktop, target_os = "macos", test))]
   fn contains(self, x: f32, y: f32) -> bool {
      let [left, top, width, height] = self.anchor;
      let [a, b] = self.at;
      ((left..=left + width).contains(&x) && (top..=top + height).contains(&y))
         || ((a..=a + WIDTH).contains(&x) && (b..=b + HEIGHT).contains(&y))
   }
}

thread_local! {
   static OPEN: Cell<Option<Open>> = const { Cell::new(None) };
   static LINK: Cell<Option<Destination>> = const { Cell::new(None) };
   static LABEL: RefCell<Option<Arc<ChannelLabel>>> = const { RefCell::new(None) };
}

pub enum Snapshot {
   Pending,
   Gone,
   Ready(Arc<VoicePreview>),
}

impl Snapshot {
   fn for_account(self, account: Option<u64>) -> Self {
      match self {
         Self::Ready(card) if Some(card.account) != account => Self::Gone,
         other => other,
      }
   }
}

fn preview_for(open: Open) -> Snapshot {
   open
      .row
      .place()
      .decorations()
      .voice(open.user, open.decorator)
      .for_account(phoenix_runtime::account::foreground_user())
}

fn inside([left, top, width, height]: [f32; 4], [x, y]: [f32; 2]) -> bool {
   (left..=left + width).contains(&x) && (top..=top + height).contains(&y)
}

fn close() {
   LABEL.take();
   LINK.set(None);
   CANDIDATE.set(None);
   if OPEN.take().is_some() {
      VISIBLE.store(0, Ordering::Relaxed);
      modal::refresh_overlays();
   }
}

/// # Safety
/// The live GPUI `PlatformInput` before dispatch transfers ownership to
/// Discord.
#[cfg(any(x86_desktop, target_os = "macos", test))]
pub unsafe fn input(window: *mut c_void, event: *const u8) {
   if event.is_null() {
      return;
   }
   let window = window as usize;
   // SAFETY: the event starts with a u32 PlatformInput tag.
   let tag = unsafe { event.cast::<u32>().read_unaligned() };
   if tag == POINTER_INPUT.scroll {
      // Another pane can scroll without repainting this row. Keep its
      // bounds as a redraw hint. Only a fresh paint can open the card.
      close();
   } else if tag == POINTER_INPUT.moved {
      // SAFETY: the moved variant stores two pixel coordinates at
      // move_position.
      let [x, y] = unsafe {
         event
            .add(POINTER_INPUT.move_position)
            .cast::<[f32; 2]>()
            .read_unaligned()
      };
      if Open::for_window(window).is_some_and(|open| open.contains(x, y)) {
         return;
      }
      let hit = ICONS.with_borrow(|icons| {
         let icon = icons
            .values()
            .filter(|icon| {
               icon.window == window
                  && icon.bounds.is_some_and(|rect| inside(rect, [x, y]))
                  && icon.preview.strong_count() > 0
            })
            .max_by_key(|icon| icon.touched)?;
         let card = icon.preview.upgrade()?;
         Some((card.user, card.decorator, icon.row))
      });
      let previous = CANDIDATE.get();
      close();
      if let Some((user, decorator, row)) = hit {
         CANDIDATE.set(Some(Candidate {
            decorator,
            window,
            user,
            row,
            point: [x, y],
         }));
         if !previous.is_some_and(|hit| {
            hit.window == window && hit.user == user && hit.decorator == decorator && hit.row == row
         }) {
            row.place().redraw();
         }
      }
   }
}

// The decorator supplies the route, but only the host can name a clickable
// destination. Resolve just the hovered card, never on the render thread.
#[derive(Clone, Default, PartialEq, Eq)]
struct Details {
   missing_rows: bool,
   name:         String,
   server:       Option<String>,
   icon:         Option<String>,
   portraits:    HashMap<u64, String>,
}

struct ChannelLabel {
   preview: Weak<VoicePreview>,
   details: std::sync::Mutex<Details>,
}

impl ChannelLabel {
   fn display(card: &Arc<VoicePreview>) -> Details {
      let label = LABEL.with_borrow_mut(|slot| {
         let preview = Arc::downgrade(card);
         if let Some(label) = slot.as_ref().filter(|label| label.preview.ptr_eq(&preview)) {
            return label.clone();
         }
         let label = Arc::new(Self {
            preview,
            details: std::sync::Mutex::default(),
         });
         *slot = Self::request(Arc::downgrade(&label)).then(|| label.clone());
         label
      });
      label
         .details
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner)
         .clone()
   }

   fn request(label: Weak<Self>) -> bool {
      static WORKER: OnceLock<mpsc::Sender<Weak<ChannelLabel>>> = OnceLock::new();
      if let Some(tx) = WORKER.get() {
         return tx.send(label).is_ok();
      }
      let (tx, rx) = mpsc::channel::<Weak<Self>>();
      if let Err(err) = std::thread::Builder::new()
         .name("voice-label".to_owned())
         .spawn(move || Self::run(&rx, channel_details))
      {
         log::warn!("voice label worker: {err}");
         return false;
      }
      WORKER.get_or_init(|| tx).send(label).is_ok()
   }

   fn run(
      rx: &std::sync::mpsc::Receiver<Weak<Self>>,
      mut lookup: impl FnMut(&VoicePreview) -> Option<Details>,
   ) {
      use std::{
         sync::mpsc::RecvTimeoutError,
         time::Duration,
      };

      const DELAYS: [u64; 4] = [100, 300, 1000, 2000];
      while let Ok(mut pending) = rx.recv() {
         let mut delays = DELAYS.into_iter();
         while let Some(card) = pending.upgrade().and_then(|label| label.preview.upgrade()) {
            if let Some(details) = lookup(&card) {
               let Some(active) = pending.upgrade() else {
                  break;
               };
               let complete = !details.name.is_empty() && !details.missing_rows;
               let mut current = active
                  .details
                  .lock()
                  .unwrap_or_else(std::sync::PoisonError::into_inner);
               if *current != details {
                  *current = details;
                  drop(current);
                  modal::refresh_overlays();
               }
               if complete {
                  break;
               }
            }
            // Keep retrying a visible card at most once per five seconds
            // after the initial burst. A new hover interrupts the wait.
            drop(card);
            let delay = Duration::from_millis(delays.next().unwrap_or(5000));
            match rx.recv_timeout(delay) {
               Ok(next) => {
                  pending = next;
                  delays = DELAYS.into_iter();
               },
               Err(RecvTimeoutError::Timeout) => {},
               Err(RecvTimeoutError::Disconnected) => return,
            }
         }
      }
   }
}

const DETAILS_SQL: &str = r"
   SELECT coalesce(nullif(trim(json_extract(CAST(c.v AS TEXT), '$.name')), ''),
                   CASE WHEN ?2 = '00000000000000000000' AND c.k IS NOT NULL
                        THEN 'Private call' END) AS channel,
          json_extract(CAST(g.v AS TEXT), '$.properties.name') AS guild,
          json_extract(CAST(g.v AS TEXT), '$.properties.icon') AS icon,
          ids.value AS user_id,
          json_extract(CAST(u.v AS TEXT), '$.avatar') AS avatar,
          json_extract(CAST(m.v AS TEXT), '$.avatar') AS member_avatar,
          u.k AS cached_user, m.k AS cached_member, g.k AS cached_guild
   FROM json_each(?3) ids
   LEFT JOIN channels c ON c.k = ?1
   LEFT JOIN guilds g ON g.k = ?2
   LEFT JOIN users u ON u.k = ids.value
   LEFT JOIN members m ON m.k = ?2 || ':' || ids.value";

fn channel_details(card: &VoicePreview) -> Option<Details> {
   use phoenix_runtime::store;
   let files = phoenix_runtime::state()?.files_dir();
   let account = card.account.to_string();
   if store::front_account(&files).as_ref() != Some(&account) {
      return None;
   }
   let db = files.join("store").join(&account).join("cache.sqlite");
   let guild = format!("{:020}", card.guild.unwrap_or(0));
   let key = format!("{guild}:{:020}", card.channel);
   let mut users = card
      .participants
      .iter()
      .map(|id| format!("{id:020}"))
      .collect::<Vec<_>>();
   if users.is_empty() {
      users.push(format!("{:020}", card.user));
   }
   let rows = store::query(&db, DETAILS_SQL, &[
      key,
      guild,
      serde_json::to_string(&users).ok()?,
   ])
   .ok()?;
   if store::front_account(&files).as_ref() != Some(&account) {
      return None;
   }
   Some(details_from_rows(card.guild, &rows))
}

fn details_from_rows(guild: Option<u64>, rows: &phoenix_runtime::store::Rows) -> Details {
   let text = |column| {
      rows
         .first(column)?
         .text()
         .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
         .filter(|s| !s.is_empty())
   };
   let mut data = Details {
      missing_rows: false,
      name:         text("channel").unwrap_or_default(),
      server:       text("guild"),
      icon:         guild.zip(text("icon")).and_then(|(id, hash)| {
         valid_hash(&hash)
            .then(|| format!("https://cdn.discordapp.com/icons/{id}/{hash}.png?size=32"))
      }),
      portraits:    HashMap::new(),
   };
   for row in &rows.rows {
      let [.., user, global, member, user_key, member_key, guild_key] = row.as_slice() else {
         continue;
      };
      // A null avatar on an existing user is a real default picture.
      // A server portrait may arrive after the global user.
      data.missing_rows |= user_key.text().is_none()
         || (guild.is_some() && (member_key.text().is_none() || guild_key.text().is_none()));
      let Some(id) = user.text().and_then(|s| s.parse::<u64>().ok()) else {
         continue;
      };
      if let Some((server, hash)) = guild.zip(member.text().filter(|hash| valid_hash(hash))) {
         data.portraits.insert(
            id,
            format!(
               "https://cdn.discordapp.com/guilds/{server}/users/{id}/avatars/{hash}.png?size=64"
            ),
         );
      } else if let Some(hash) = global.text().filter(|hash| valid_hash(hash)) {
         data.portraits.insert(id, avatar(id, Some(hash)));
      }
   }
   data
}

// Listener data is one machine word. Bind it to the whole displayed
// route and retire the token when the card closes or changes destination.
#[derive(Clone, Copy)]
struct Destination {
   account:   u64,
   user:      u64,
   decorator: u64,
   token:     u64,
   guild:     Option<u64>,
   channel:   u64,
}

impl Destination {
   fn matches(self, card: &VoicePreview) -> bool {
      self.account == card.account
         && self.user == card.user
         && self.decorator == card.decorator
         && self.guild == card.guild
         && self.channel == card.channel
   }

   fn bind(card: &VoicePreview) -> u64 {
      if let Some(current) = LINK.get().filter(|dest| dest.matches(card)) {
         return current.token;
      }
      let token = tick();
      LINK.set(Some(Self {
         account: card.account,
         user: card.user,
         decorator: card.decorator,
         token,
         guild: card.guild,
         channel: card.channel,
      }));
      token
   }

   fn accepts(token: u64, card: &VoicePreview) -> bool {
      LINK
         .get()
         .is_some_and(|dest| dest.token == token && dest.matches(card))
   }
}

fn link(card: &VoicePreview) -> String {
   let guild = card
      .guild
      .map_or_else(|| "@me".to_owned(), |id| id.to_string());
   format!("discord://-/channels/{guild}/{}", card.channel)
}

const FAILURE: &str = "Could not open the voice channel.";
type Launcher = mpsc::SyncSender<(u64, String)>;

fn launch_worker(
   open: impl Fn(u64, &str) -> std::io::Result<Option<Child>> + Send + 'static,
) -> std::io::Result<Launcher> {
   use std::time::Duration;

   const MAX_FORWARDERS: usize = 16;
   let (tx, rx) = mpsc::sync_channel::<(u64, String)>(1);
   std::thread::Builder::new()
      .name("voice-channel".to_owned())
      .spawn(move || {
         // Some builds keep the forwarding process alive until Phoenix exits.
         // Reap finished children without holding up the next click.
         let mut children = Vec::<Child>::new();
         loop {
            let next = if children.is_empty() {
               rx.recv().ok()
            } else {
               let next = rx.recv_timeout(Duration::from_secs(1));
               children.retain_mut(|child| {
                  match child.try_wait() {
                     Ok(None) => true,
                     Ok(Some(status)) if status.success() => false,
                     _ => {
                        phoenix_ui_desktop::toast(FAILURE);
                        false
                     },
                  }
               });
               if matches!(next, Err(mpsc::RecvTimeoutError::Timeout)) {
                  continue;
               }
               next.ok()
            };
            let Some((account, url)) = next else { break };
            if children.len() == MAX_FORWARDERS {
               // Only retire a helper this worker spawned. The running
               // Phoenix client receiving the links is never in this list.
               let mut oldest = children.remove(0);
               if oldest.kill().and_then(|()| oldest.wait()).is_err() {
                  children.push(oldest);
                  phoenix_ui_desktop::toast(FAILURE);
                  continue;
               }
            }
            match open(account, &url) {
               Ok(Some(child)) => children.push(child),
               Ok(None) => {},
               Err(_) => phoenix_ui_desktop::toast(FAILURE),
            }
         }
         for mut child in children {
            let _ = child.wait();
         }
      })?;
   Ok(tx)
}

fn open_channel(account: u64, url: &str) -> std::io::Result<Option<Child>> {
   // The registered discord:// handler may be a different client. Forward
   // the link through this Phoenix installation only.
   let exe = std::env::current_exe()?;
   if phoenix_runtime::account::foreground_user() != Some(account) {
      return Ok(None);
   }
   Command::new(exe)
      .arg(url)
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null())
      .spawn()
      .map(Some)
}

fn enqueue(card: &VoicePreview) -> bool {
   static WORKER: OnceLock<Launcher> = OnceLock::new();
   let worker = if let Some(worker) = WORKER.get() {
      worker
   } else {
      let Ok(tx) = launch_worker(open_channel) else {
         return false;
      };
      WORKER.get_or_init(|| tx)
   };
   worker.try_send((card.account, link(card))).is_ok()
}

unsafe fn on_press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE
         || !crate::double_click::primary_press(event.cast())
         || !modal::hovered(hitbox, window)
      {
         return;
      }
      let Some(open) = Open::for_window(window as usize) else {
         return;
      };
      let preview = match preview_for(open) {
         Snapshot::Ready(card) => card,
         Snapshot::Pending => return,
         Snapshot::Gone => {
            close();
            return;
         },
      };
      if !Destination::accepts(data as u64, &preview) {
         return;
      }
      close();
      // SAFETY: this callback runs during the live App's input dispatch.
      unsafe { modal::stop_propagation(app) };
      if !enqueue(&preview) {
         phoenix_ui_desktop::toast(FAILURE);
      }
   });
}

fn valid_hash(hash: &str) -> bool {
   let hex = hash.strip_prefix("a_").unwrap_or(hash);
   hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn avatar(user: u64, hash: Option<&str>) -> String {
   if let Some(hash) = hash.filter(|hash| valid_hash(hash)) {
      return format!("https://cdn.discordapp.com/avatars/{user}/{hash}.png?size=64");
   }
   format!(
      "https://cdn.discordapp.com/embed/avatars/{}.png",
      (user >> 22) % 6
   )
}

fn speaker_icon(row: &mut RawDiv, size: f32, tint: [f32; 4]) {
   const SPEAKER: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 8v8a4.5 4.5 0 0 0 2.5-4zM14 3.2v2.1a7 7 0 0 1 0 13.4v2.1a9 9 0 0 0 0-17.6z"/></svg>"#;
   if let Some(mut icon) =
      crate::icons::register(SPEAKER).and_then(|path| gpui::svg_any(path, gpui_px(size), tint))
   {
      gpui::push_any(row, &mut icon);
   }
}

fn breadcrumb(card: &VoicePreview, details: &Details) -> Option<RawDiv> {
   if details.name.is_empty() {
      LINK.set(None);
      let kind = if card.guild.is_some() {
         "Channel"
      } else {
         "DM"
      };
      let text = color_to_hsla(sunbird_palette().text, None);
      return gpui::text_line(&format!("{kind} {}", card.channel), text, 13.0, Some(600.0));
   }
   let wrapper = gpui::h_row(0.0, false)?;
   let mut link = gpui::h_row(3.0, false)?;
   let tint = if color_to_hsla(sunbird_palette().bg_surface, None)[2] < 0.5 {
      gpui::argb_to_hsla(0xFFCD_D4FF)
   } else {
      gpui::argb_to_hsla(0xFF38_44A5)
   };
   if let Some(url) = &details.icon
      && let Some(mut icon) = gpui::image_any(url, 14.0, 14.0, 7.0)
   {
      gpui::push_any(&mut link, &mut icon);
   }
   if let Some(server) = &details.server {
      let mut guild = gpui::text_line(server, tint, 13.0, Some(600.0))?;
      gpui::style_div(&mut guild, |s| {
         s.clip_name_suffix();
         s.length(s.at.max_size[0], gpui_px(80.0));
      });
      link = gpui::push_div(link, guild);
      link = gpui::push_div(link, gpui::text_line("›", tint, 13.0, Some(700.0))?);
   }
   speaker_icon(&mut link, 14.0, tint);
   let mut name = gpui::text_line(&details.name, tint, 13.0, Some(600.0))?;
   gpui::style_div(&mut name, |s| {
      s.clip_name_suffix();
      s.float(s.at.flex_shrink, 1.0);
   });
   link = gpui::push_div(link, name);
   let pal = sunbird_palette();
   gpui::style_div(&mut link, |s| {
      s.length(s.at.max_size[0], gpui_px(WIDTH - 26.0));
      s.set(s.at.mouse_cursor, gpui::CURSOR_POINTING_HAND);
      s.solid_background(color_to_hsla(pal.accent, Some(0.25)));
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(3.0));
   });
   #[cfg(x86_desktop)]
   gpui::hover_style(&mut link, "sunbird-voice-channel", |s| {
      s.solid_background(color_to_hsla(pal.accent, Some(0.5)));
   });
   modal::listen_mouse_down(&mut link, Destination::bind(card) as *mut u8, &PRESS);
   Some(gpui::push_div(wrapper, link))
}

fn participant_row(preview: &VoicePreview, details: &Details) -> Option<RawDiv> {
   let pal = sunbird_palette();
   let mut people = gpui::h_row(0.0, false)?;
   speaker_icon(&mut people, 18.0, color_to_hsla(pal.text_muted, None));
   let mut drawn = 0;
   for user in &preview.participants {
      let url = details
         .portraits
         .get(user)
         .cloned()
         .unwrap_or_else(|| avatar(*user, None));
      let Some(mut img) = gpui::image_any(&url, 24.0, 24.0, 12.0) else {
         continue;
      };
      let mut ring = gpui::h_row(0.0, false)?;
      gpui::style_div(&mut ring, |s| {
         s.lengths(&s.at.size, gpui_px(26.0));
         s.lengths(&s.at.padding, gpui_px(1.0));
         s.lengths(&s.at.corner_radii, gpui_px(13.0));
         s.solid_background(color_to_hsla(pal.bg_surface, None));
         s.length(s.at.margin[3], gpui_px(if drawn == 0 { 4.0 } else { -6.0 }));
         s.float(s.at.flex_shrink, 0.0);
      });
      if gpui::push_any(&mut ring, &mut img) {
         people = gpui::push_div(people, ring);
         drawn += 1;
      }
   }
   if preview.total > drawn {
      let rest = if drawn == 0 {
         format!("  {} in voice", preview.total)
      } else {
         format!(" +{}", preview.total - drawn)
      };
      people = gpui::push_div(
         people,
         gpui::text_line(&rest, color_to_hsla(pal.text, None), 12.0, Some(600.0))?,
      );
   }
   Some(people)
}

pub fn build(window: usize) -> Option<RawDiv> {
   let open = Open::for_window(window)?;
   VISIBLE.store(open.user, Ordering::Relaxed);
   let preview = match preview_for(open) {
      Snapshot::Ready(card) => card,
      Snapshot::Pending => return None,
      Snapshot::Gone => {
         close();
         return None;
      },
   };
   let pal = sunbird_palette();
   let text = color_to_hsla(pal.text, None);
   let mut card = gpui::v_stack(6.0)?;
   gpui::style_div(&mut card, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(open.at[1]));
      s.length(s.at.inset[3], gpui_px(open.at[0]));
      s.length(s.at.size[0], gpui_px(WIDTH));
      s.length(s.at.size[1], gpui_px(HEIGHT));
      s.lengths(&s.at.padding, gpui_px(10.0));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(12.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, color_to_hsla(pal.border, None));
      s.solid_background(color_to_hsla(pal.bg_surface, None));
   });
   modal::swallow_presses(&mut card);
   let heading = if preview.source == "voice-indicator" {
      "In Voice Chat".to_owned()
   } else {
      format!("Voice · {}", preview.source)
   };
   let mut title = gpui::text_line(&heading, text, 14.0, Some(700.0))?;
   gpui::style_div(&mut title, gpui::Style::clip_name_suffix);
   card = gpui::push_div(card, title);
   let details = ChannelLabel::display(&preview);
   card = gpui::push_div(card, breadcrumb(&preview, &details)?);
   Some(gpui::push_div(card, participant_row(&preview, &details)?))
}

#[cfg(test)]
mod tests {
   use super::{
      Open,
      VoicePreview,
      avatar,
      link,
   };

   #[test]
   fn temporary_paths_require_an_inline_copy() {
      let alias = "sv/00010000000000000001";
      for copied in [false, true] {
         let builder = super::Paths::new("voice_preview_test");
         builder.probe.set(alias.to_owned()).unwrap();
         let mut buffer = [0u8; 64];
         buffer[8] = if copied { 23 } else { 24 };
         buffer[9..32].copy_from_slice(alias.as_bytes());
         builder.check(alias, buffer.as_ptr().addr(), buffer.len());
         assert_eq!(builder.inline.get(), Some(&copied));
      }
   }

   fn speaker() -> std::sync::Arc<VoicePreview> {
      std::sync::Arc::new(VoicePreview {
         account:      1,
         source:       "voice-indicator".to_owned(),
         decorator:    12,
         user:         9,
         guild:        Some(22),
         channel:      41,
         participants: Vec::new(),
         total:        1,
      })
   }

   #[test]
   fn named_channel_waits_for_missing_users_but_accepts_default_avatars() {
      use std::sync::{
         Arc,
         mpsc,
      };
      let card = speaker();
      let label = Arc::new(super::ChannelLabel {
         preview: Arc::downgrade(&card),
         details: std::sync::Mutex::default(),
      });
      let (tx, rx) = mpsc::channel();
      tx.send(Arc::downgrade(&label)).unwrap();
      let mut tx = Some(tx);
      let mut attempts = 0;
      super::ChannelLabel::run(&rx, |_| {
         attempts += 1;
         if attempts == 2 {
            drop(tx.take());
         }
         Some(super::Details {
            name: "General".to_owned(),
            missing_rows: attempts == 1,
            ..super::Details::default()
         })
      });
      assert_eq!(attempts, 2);
   }

   #[test]
   fn visible_channel_recovers_after_three_misses_without_another_hover() {
      use std::sync::{
         Arc,
         mpsc,
      };
      let card = speaker();
      let label = Arc::new(super::ChannelLabel {
         preview: Arc::downgrade(&card),
         details: std::sync::Mutex::default(),
      });
      let (tx, rx) = mpsc::channel();
      tx.send(Arc::downgrade(&label)).unwrap();
      let mut sender = Some(tx);
      let mut attempts = 0;
      super::ChannelLabel::run(&rx, |_| {
         attempts += 1;
         if attempts == 4 {
            drop(sender.take());
            return Some(super::Details {
               name: "General".to_owned(),
               ..super::Details::default()
            });
         }
         None
      });
      assert_eq!(label.details.lock().unwrap().name, "General");
   }

   #[test]
   fn dm_hover_opens_without_a_repaint_and_ignores_expired_rows() {
      let card = speaker();
      let direct = super::register_direct(&card);
      for id in 0..=super::MAX_TARGETS {
         super::register(&card, super::Row::Message(id as u64));
      }
      assert_eq!(super::register_direct(&card), direct);
      super::direct_hover(direct, 7, [10.0, 30.0, 14.0, 14.0]);
      assert!(Open::for_window(8).is_none());
      let open = Open::for_window(7).unwrap();
      super::close();
      assert_eq!(
         (open.user, open.decorator, open.row),
         (9, 12, super::Row::Direct)
      );
      drop(card);
      super::direct_hover(direct, 7, [10.0, 30.0, 14.0, 14.0]);
      assert!(super::OPEN.get().is_none());
   }

   #[test]
   fn inline_paths_track_only_their_own_row_and_expire_independently_of_the_asset() {
      let card = speaker();
      let marker = super::alias(&card, super::Row::Member, "speaker").unwrap();
      let key = super::register(&card, super::Row::Member);
      assert_ne!(key, super::register(&card, super::Row::Profile));
      let tint = super::alias(&card, super::Row::Message(100), "speaker").unwrap();
      assert_eq!(tint.len(), 23);
      assert_ne!(marker, tint);
      let rect = [110.0, 200.0, 16.0, 16.0];
      let header_rect = [80.0, 80.0, 18.0, 18.0];
      super::paint(7, marker.as_bytes(), rect);
      super::paint(7, tint.as_bytes(), header_rect);
      let mut motion = [0u8; super::POINTER_INPUT.move_position + 8];
      motion[..4].copy_from_slice(&super::POINTER_INPUT.moved.to_ne_bytes());
      for coord in motion[super::POINTER_INPUT.move_position..]
         .as_chunks_mut::<4>()
         .0
      {
         coord.copy_from_slice(&90.0f32.to_ne_bytes());
      }
      // SAFETY: motion contains the pointer tag and both pixel coordinates.
      unsafe { super::input(7usize as *mut _, motion.as_ptr()) };
      super::paint(7, marker.as_bytes(), rect);
      assert!(super::OPEN.get().is_none());
      let mut other = (*card).clone();
      other.decorator = 13;
      let other = std::sync::Arc::new(other);
      let second = super::alias(&other, super::Row::Message(100), "speaker").unwrap();
      super::paint(7, second.as_bytes(), header_rect);
      assert!(super::OPEN.get().is_none());
      super::paint(7, tint.as_bytes(), header_rect);
      assert_eq!(super::OPEN.get().unwrap().decorator, 12);
      assert!(matches!(
         super::OPEN.get().unwrap().row,
         super::Row::Message(100)
      ));
      super::paint(7, tint.as_bytes(), rect);
      assert!(super::OPEN.get().is_none());
      let event = super::POINTER_INPUT.scroll;
      // Scrolling chat can leave a sidebar row untouched. Moving back to
      // its speaker requests a repaint, which must confirm the hit.
      super::paint(7, marker.as_bytes(), header_rect);
      // SAFETY: scroll reads only the tag, and motion carries both coordinates.
      unsafe {
         super::input(7usize as *mut _, std::ptr::from_ref(&event).cast());
         super::input(7usize as *mut _, motion.as_ptr());
      }
      assert!(super::OPEN.get().is_none());
      super::paint(7, second.as_bytes(), rect);
      assert!(super::OPEN.get().is_none());
      super::paint(7, marker.as_bytes(), header_rect);
      assert_eq!(super::OPEN.take().unwrap().row, super::Row::Member);
      for id in 200..1400 {
         super::register(&card, super::Row::Message(id));
      }
      super::ICONS.with_borrow(|icons| {
         assert!(!icons.contains_key(&key));
         assert_eq!(icons.len(), super::MAX_TARGETS);
      });
      drop(card);
      assert_eq!(super::asset(&marker), Some("speaker"));
   }

   #[test]
   fn cached_cards_and_press_tokens_cannot_cross_accounts() {
      use super::{
         Destination,
         Snapshot,
      };
      let card = speaker();
      let token = Destination::bind(&card);
      for account in [None, Some(2)] {
         assert!(matches!(
            Snapshot::Ready(card.clone()).for_account(account),
            Snapshot::Gone
         ));
      }
      assert!(matches!(
         Snapshot::Ready(card.clone()).for_account(Some(1)),
         Snapshot::Ready(_)
      ));
      let mut replacement = (*card).clone();
      replacement.account = 2;
      assert!(!Destination::accepts(token, &replacement));
      assert_ne!(Destination::bind(&replacement), token);
      super::close();
   }

   #[test]
   fn channel_links_preserve_the_call_context() {
      let preview = speaker();
      assert_eq!(super::ChannelLabel::display(&preview).name, "");
      let mut card = (*preview).clone();
      assert_eq!(link(&card), "discord://-/channels/22/41");
      let token = super::Destination::bind(&card);
      assert!(super::Destination::accepts(token, &card));
      card.guild = Some(23);
      assert!(!super::Destination::accepts(token, &card));
      card.guild = None;
      assert!(!super::Destination::accepts(token, &card));
      let dm = super::Destination::bind(&card);
      assert!(!super::Destination::accepts(token, &card));
      assert!(super::Destination::accepts(dm, &card));
      assert_eq!(link(&card), "discord://-/channels/@me/41");
      super::close();
      assert!(!super::Destination::accepts(dm, &card));
   }

   #[test]
   fn pending_clicks_keep_working_past_the_forwarder_limit() {
      use std::{
         io::Write,
         process::{
            Command,
            Stdio,
         },
         sync::mpsc,
         time::Duration,
      };
      let (started, calls) = mpsc::channel();
      let (resume, wait) = mpsc::channel();
      let worker = super::launch_worker(move |account, url| {
         // sort waits for EOF on both Windows and Unix.
         let mut child = Command::new("sort")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
         started
            .send(((account, url.to_owned()), child.stdin.take().unwrap()))
            .unwrap();
         wait.recv().unwrap();
         Ok(Some(child))
      })
      .unwrap();
      let first = (1, "discord://-/channels/@me/41".to_owned());
      let second = (2, "discord://-/channels/22/42".to_owned());
      worker.try_send(first.clone()).unwrap();
      let (call, mut input) = calls.recv_timeout(Duration::from_secs(5)).unwrap();
      assert_eq!(call, first);
      worker.try_send(second.clone()).unwrap();
      assert!(matches!(
         worker.try_send(first),
         Err(mpsc::TrySendError::Full(_))
      ));
      resume.send(()).unwrap();
      let (call, second_input) = calls.recv_timeout(Duration::from_secs(5)).unwrap();
      assert_eq!(call, second);
      input.write_all(b"still running\n").unwrap();
      resume.send(()).unwrap();

      // Keep the input pipes open so every process outlives its handoff.
      let mut inputs = vec![input, second_input];
      for id in 3..=17 {
         worker.try_send((id, String::new())).unwrap();
         let ((account, _), stdin) = calls.recv_timeout(Duration::from_secs(5)).unwrap();
         assert_eq!(account, id);
         inputs.push(stdin);
         resume.send(()).unwrap();
      }
      assert!(inputs[0].write_all(b"retired\n").is_err());
      for stdin in &mut inputs[1..] {
         stdin.write_all(b"still running\n").unwrap();
      }
   }

   #[test]
   fn server_portraits_override_global_pictures_without_hiding_long_server_names() {
      use phoenix_runtime::store::{
         Cell,
         Rows,
      };
      let hash = "0123456789abcdef0123456789abcdef";
      let row = |id: &str, member| {
         vec![
            Cell::Text("general".into()),
            Cell::Text("A long server name that used to disappear".into()),
            Cell::Text(hash.into()),
            Cell::Text(id.into()),
            Cell::Text(hash.into()),
            member,
            Cell::Text(id.into()),
            Cell::Text(id.into()),
            Cell::Text("22".into()),
         ]
      };
      let mut rows = Rows {
         columns: [
            "channel",
            "guild",
            "icon",
            "user_id",
            "avatar",
            "member_avatar",
            "cached_user",
            "cached_member",
            "cached_guild",
         ]
         .map(str::to_owned)
         .to_vec(),
         rows:    vec![
            row("1", Cell::Text(format!("a_{hash}"))),
            row("2", Cell::Null),
            row("3", Cell::Text("../invalid".into())),
         ],
      };
      let mut late = row("1", Cell::Null);
      late[1] = Cell::Null;
      late[2] = Cell::Null;
      late[8] = Cell::Null;
      let loaded = std::mem::replace(&mut rows.rows, vec![late]);
      assert!(super::details_from_rows(Some(22), &rows).missing_rows);
      assert!(!super::details_from_rows(None, &rows).missing_rows);
      rows.rows[0][8] = Cell::Text("22".into());
      rows.rows[0][1] = Cell::Text("Server".into());
      assert!(!super::details_from_rows(Some(22), &rows).missing_rows);
      rows.rows = loaded;
      // A late member row should replace the temporary global picture.
      let present = std::mem::replace(&mut rows.rows[0], row("1", Cell::Null));
      rows.rows[0][7] = Cell::Null;
      let pending = super::details_from_rows(Some(22), &rows);
      assert!(pending.missing_rows);
      assert_eq!(pending.portraits[&1], avatar(1, Some(hash)));
      assert!(!super::details_from_rows(None, &rows).missing_rows);
      rows.rows[0] = present;
      let details = super::details_from_rows(Some(22), &rows);
      assert!(!details.missing_rows);
      assert_eq!(details.name, "general");
      assert_eq!(
         details.server.as_deref(),
         Some("A long server name that used to disappear")
      );
      assert_eq!(
         details.icon,
         Some(format!(
            "https://cdn.discordapp.com/icons/22/{hash}.png?size=32"
         ))
      );
      assert_eq!(
         details.portraits[&1],
         format!("https://cdn.discordapp.com/guilds/22/users/1/avatars/a_{hash}.png?size=64")
      );
      for user in [2, 3] {
         assert_eq!(details.portraits[&user], avatar(user, Some(hash)));
      }
   }

   #[test]
   fn only_avatar_hashes_reach_the_cdn_path() {
      let hash = "a_0123456789abcdef0123456789abcdef";
      assert_eq!(
         avatar(42, Some(hash)),
         format!("https://cdn.discordapp.com/avatars/42/{hash}.png?size=64")
      );
      let user = 8 << 22;
      assert_eq!(
         avatar(user, None),
         "https://cdn.discordapp.com/embed/avatars/2.png"
      );
      assert_eq!(avatar(user, Some("../other")), avatar(user, None));
   }

   #[test]
   fn pointer_can_cross_from_icon_to_card() {
      let open = Open::new(1, 1, 12, super::Row::Member, [100.0, 150.0, 16.0, 16.0]);
      for y in 90u16..=160 {
         assert!(open.contains(108.0, f32::from(y)));
      }
      assert!(!open.contains(150.0, 160.0));
   }
}
