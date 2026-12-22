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
   sync::{
      Arc,
      Weak,
      atomic::{
         AtomicU64,
         Ordering,
      },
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
   mana_theme::{
      color_to_hsla,
      sunbird_palette,
   },
   modal,
};

const WIDTH: f32 = 252.0;
const HEIGHT: f32 = 98.0;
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

pub fn wanted() -> bool {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   let dispatch = crate::gpui_shortcuts::ready();
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   let dispatch = false;
   dispatch
      && (phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::MemberName)
         || phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::AuthorName))
      && modal::hooked()
      && crate::elements::supported()
}

// Node SVG leaves have no interactivity or element ID. A temporary tint
// identifies the leaf until paint, where the renderer has its actual bounds.
// Only live cache entries own a tag. Restore the plugin color before drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
   Member,
   Message(u64),
}

impl Row {
   const fn place(self) -> crate::members::Place {
      match self {
         Self::Member => crate::members::Place::Members,
         Self::Message(_) => crate::members::Place::Headers,
      }
   }
}

struct Icon {
   row:     Row,
   preview: Weak<VoicePreview>,
   color:   Option<u32>,
   window:  usize,
   bounds:  Option<[f32; 4]>,
}

#[derive(Clone, Copy)]
struct Candidate {
   window: usize,
   user:   u64,
   row:    Row,
   point:  [f32; 2],
}

thread_local! {
   static ICONS: RefCell<HashMap<u32, Icon>> = RefCell::default();
   // A virtual list can discard a row without painting the old location.
   // Confirm a prospective hit with one fresh render before opening the card.
   static CANDIDATE: Cell<Option<Candidate>> = const { Cell::new(None) };
   static NEXT: Cell<u16> = const { Cell::new(0) };
}

pub fn marker(preview: &Arc<VoicePreview>, color: Option<u32>) -> Option<u32> {
   if !wanted() {
      return None;
   }
   register(preview, color, Row::Member)
}

pub fn header_marker(preview: &Arc<VoicePreview>, color: Option<u32>, message: u64) -> Option<u32> {
   if !wanted() {
      return None;
   }
   register(preview, color, Row::Message(message))
}

fn register(preview: &Arc<VoicePreview>, color: Option<u32>, row: Row) -> Option<u32> {
   ICONS.with_borrow_mut(|icons| {
      if icons.len() >= 512 {
         icons.retain(|_, icon| icon.preview.strong_count() != 0);
      }
      // Reuse the tag across repeated renders, including cached GPUI frames.
      let weak = Arc::downgrade(preview);
      if let Some((&key, _)) = icons
         .iter()
         .find(|(_, item)| item.row == row && item.preview.ptr_eq(&weak))
      {
         return Some(key);
      }
      if icons.len() >= 8192 {
         return None;
      }
      loop {
         let tag = NEXT.get();
         NEXT.set(tag.wrapping_add(1));
         let key = 0xFDB7_0000 | u32::from(tag);
         if let std::collections::hash_map::Entry::Vacant(slot) = icons.entry(key) {
            slot.insert(Icon {
               row,
               preview: weak,
               color,
               window: 0,
               bounds: None,
            });
            return Some(key);
         }
      }
   })
}

pub fn paint(
   window: usize,
   [h, s, l, a]: [f32; 4],
   bounds: impl FnOnce() -> [f32; 4],
) -> Option<[f32; 4]> {
   if (a - 253.0 / 255.0).abs() > 0.0001 {
      return None;
   }
   let key = phoenix_themes::Color::from_hsla(phoenix_themes::Hsla { h, s, l, a }).to_argb_u32();
   let (user, color, rect, row) = ICONS.with_borrow_mut(|icons| {
      let icon = icons.get_mut(&key)?;
      let preview = icon.preview.upgrade()?;
      let rect = bounds();
      icon.window = window;
      icon.bounds = Some(rect);
      Some((preview.user, icon.color, rect, icon.row))
   })?;
   if let Some(hit) = CANDIDATE.get()
      && hit.window == window
      && hit.user == user
      && hit.row == row
      && inside(rect, hit.point)
   {
      CANDIDATE.set(None);
      OPEN.set(Some(Open::new(window, user, row, rect)));
      modal::refresh_overlays();
   }
   if OPEN.get().is_some_and(|open| {
      open.user == user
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
   Some(color.map_or_else(
      || color_to_hsla(sunbird_palette().text_muted, Some(0.85)),
      gpui::argb_to_hsla,
   ))
}

#[derive(Clone, Copy, PartialEq)]
struct Open {
   row:    Row,
   window: usize,
   user:   u64,
   anchor: [f32; 4],
   at:     [f32; 2],
}

impl Open {
   fn new(window_id: usize, user: u64, row: Row, anchor: [f32; 4]) -> Self {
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
}

fn preview_for(open: Open) -> Option<Arc<VoicePreview>> {
   open
      .row
      .place()
      .decorations()
      .lookup(open.user)?
      .into_iter()
      .find_map(|item| item.voice)
}

fn inside([left, top, width, height]: [f32; 4], [x, y]: [f32; 2]) -> bool {
   (left..=left + width).contains(&x) && (top..=top + height).contains(&y)
}

fn close() {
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
      close();
      ICONS.with_borrow_mut(|icons| {
         for icon in icons.values_mut().filter(|icon| icon.window == window) {
            icon.bounds = None;
         }
      });
   } else if tag == POINTER_INPUT.moved {
      // SAFETY: the moved variant stores two pixel coordinates at
      // move_position.
      let [x, y] = unsafe {
         event
            .add(POINTER_INPUT.move_position)
            .cast::<[f32; 2]>()
            .read_unaligned()
      };
      if OPEN
         .get()
         .is_some_and(|open| open.window == window && open.contains(x, y))
      {
         return;
      }
      let hit = ICONS.with_borrow(|icons| {
         icons.values().find_map(|icon| {
            if icon.window != window || !inside(icon.bounds?, [x, y]) {
               return None;
            }
            Some((icon.preview.upgrade()?.user, icon.row))
         })
      });
      let previous = CANDIDATE.get();
      close();
      if let Some((user, row)) = hit {
         CANDIDATE.set(Some(Candidate {
            window,
            user,
            row,
            point: [x, y],
         }));
         if !previous.is_some_and(|hit| hit.window == window && hit.user == user && hit.row == row)
         {
            row.place().redraw();
         }
      }
   }
}

fn link(card: &VoicePreview) -> String {
   let guild = card
      .guild
      .map_or_else(|| "@me".to_owned(), |id| id.to_string());
   format!("discord://-/channels/{guild}/{}", card.channel)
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
      let Some(open) = OPEN.get() else { return };
      close();
      let Some(preview) = preview_for(open) else {
         return;
      };
      if preview.channel != data as u64 {
         return;
      }
      let url = link(&preview);
      // SAFETY: this callback runs during the live App's input dispatch.
      unsafe { modal::stop_propagation(app) };
      std::thread::spawn(move || crate::open_url(&url));
   });
}

fn avatar(user: u64, hash: Option<&str>) -> String {
   if let Some(hash) = hash {
      let hex = hash.strip_prefix("a_").unwrap_or(hash);
      if hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
         return format!("https://cdn.discordapp.com/avatars/{user}/{hash}.png?size=64");
      }
   }
   format!(
      "https://cdn.discordapp.com/embed/avatars/{}.png",
      (user >> 22) % 6
   )
}

pub fn build() -> Option<RawDiv> {
   let open = OPEN.get()?;
   VISIBLE.store(open.user, Ordering::Relaxed);
   let Some(preview) = preview_for(open) else {
      if !open.row.place().decorations().pending(open.user) {
         close();
      }
      return None;
   };
   let pal = sunbird_palette();
   let text = color_to_hsla(pal.text, None);
   let mut card = gpui::v_stack(5.0)?;
   gpui::style_div(&mut card, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(open.at[1]));
      s.length(s.at.inset[3], gpui_px(open.at[0]));
      s.length(s.at.size[0], gpui_px(WIDTH));
      s.length(s.at.size[1], gpui_px(HEIGHT));
      s.lengths(&s.at.padding, gpui_px(10.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, color_to_hsla(pal.border, None));
      s.solid_background(color_to_hsla(pal.bg_surface, None));
   });
   modal::swallow_presses(&mut card);
   card = gpui::push_div(
      card,
      gpui::text_line("In Voice Chat", text, 13.0, Some(700.0))?,
   );
   let mut channel = gpui::text_line(&preview.label, text, 13.0, Some(600.0))?;
   gpui::style_div(&mut channel, |s| {
      s.clip_name_suffix();
      s.set(s.at.mouse_cursor, gpui::CURSOR_POINTING_HAND);
      s.solid_background(color_to_hsla(pal.accent, Some(0.25)));
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(4.0));
   });
   #[cfg(x86_desktop)]
   gpui::hover_style(&mut channel, "sunbird-voice-channel", |s| {
      s.solid_background(color_to_hsla(pal.accent, Some(0.5)));
   });
   modal::listen_mouse_down(&mut channel, preview.channel as *mut u8, &PRESS);
   card = gpui::push_div(card, channel);
   let mut people = gpui::h_row(3.0, false)?;
   let mut drawn = 0;
   for (user, hash) in &preview.participants {
      if let Some(mut img) = gpui::image_any(&avatar(*user, hash.as_deref()), 24.0, 24.0, 12.0)
         && gpui::push_any(&mut people, &mut img)
      {
         drawn += 1;
      }
   }
   if preview.total > drawn {
      let rest = if drawn == 0 {
         format!("{} in voice", preview.total)
      } else {
         format!("+{}", preview.total - drawn)
      };
      people = gpui::push_div(people, gpui::text_line(&rest, text, 12.0, None)?);
   }
   Some(gpui::push_div(card, people))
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
   fn node_color_carries_the_member_to_paint_until_eviction() {
      let card = std::sync::Arc::new(VoicePreview {
         label:        "General".to_owned(),
         user:         9,
         guild:        Some(22),
         channel:      41,
         participants: Vec::new(),
         total:        1,
      });
      let color = 0xFFF2_3F43;
      let key = super::register(&card, Some(color), super::Row::Member).unwrap();
      let first = super::register(&card, Some(color), super::Row::Message(100)).unwrap();
      let second = super::register(&card, Some(color), super::Row::Message(101)).unwrap();
      assert_ne!(first, key);
      assert_ne!(first, second);
      let rgba = crate::accessories::argb_to_rgba(key);
      let hsla = phoenix_themes::Color::from_rgba_u32(rgba).to_hsla();
      let marker = [hsla.h, hsla.s, hsla.l, hsla.a];
      let rect = [110.0, 200.0, 16.0, 16.0];
      let painted = super::paint(7, marker, || rect).unwrap();
      assert_eq!(
         painted.map(f32::to_bits),
         crate::gpui::argb_to_hsla(color).map(f32::to_bits)
      );
      super::ICONS.with_borrow(|icons| {
         let icon = &icons[&key];
         assert_eq!(icon.window, 7);
         assert_eq!(icon.preview.upgrade().unwrap().user, 9);
         assert!(super::inside(icon.bounds.unwrap(), [115.0, 210.0]));
      });
      let header =
         phoenix_themes::Color::from_rgba_u32(crate::accessories::argb_to_rgba(first)).to_hsla();
      let tint = [header.h, header.s, header.l, header.a];
      let header_rect = [80.0, 80.0, 18.0, 18.0];
      super::paint(7, tint, || header_rect).unwrap();
      let mut motion = [0u8; super::POINTER_INPUT.move_position + 8];
      motion[..4].copy_from_slice(&super::POINTER_INPUT.moved.to_ne_bytes());
      for coord in motion[super::POINTER_INPUT.move_position..].as_chunks_mut::<4>().0 {
         coord.copy_from_slice(&90.0f32.to_ne_bytes());
      }
      // SAFETY: motion contains the pointer tag and both pixel coordinates.
      unsafe { super::input(7usize as *mut _, motion.as_ptr()) };
      super::paint(7, marker, || rect).unwrap();
      assert!(super::OPEN.get().is_none());
      super::paint(7, tint, || header_rect).unwrap();
      assert!(matches!(
         super::OPEN.get().unwrap().row,
         super::Row::Message(100)
      ));
      super::paint(7, tint, || rect).unwrap();
      assert!(super::OPEN.get().is_none());
      let event = super::POINTER_INPUT.scroll;
      // SAFETY: scroll handling reads only the event's tag.
      unsafe { super::input(7usize as *mut _, std::ptr::from_ref(&event).cast()) };
      super::ICONS.with_borrow(|icons| assert!(icons[&key].bounds.is_none()));
      drop(card);
      assert!(super::paint(7, marker, || rect).is_none());
   }

   #[test]
   fn channel_links_preserve_the_call_context() {
      let mut card = VoicePreview {
         label:        "General".to_owned(),
         user:         8,
         guild:        Some(22),
         channel:      41,
         participants: Vec::new(),
         total:        1,
      };
      assert_eq!(link(&card), "discord://-/channels/22/41");
      card.guild = None;
      assert_eq!(link(&card), "discord://-/channels/@me/41");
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
      let open = Open {
         row:    super::Row::Member,
         window: 1,
         user:   1,
         anchor: [100.0, 150.0, 16.0, 16.0],
         at:     [5.0, 52.0],
      };
      for y in 90u16..=160 {
         assert!(open.contains(108.0, f32::from(y)));
      }
      assert!(!open.contains(150.0, 160.0));
   }
}
