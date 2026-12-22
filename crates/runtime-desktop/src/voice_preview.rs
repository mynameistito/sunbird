//! Interactive voice previews for member-name decorations. The drawing cache
//! owns each preview. Mouse listeners carry only the member's snowflake.

use std::{
   cell::Cell,
   ffi::c_void,
   sync::{
      Arc,
      OnceLock,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_runtime::VoicePreview;
use phoenix_sigs::locate::scroll::MouseMove;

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

static MOVES: OnceLock<MouseMove> = OnceLock::new();
static MOVE: RcFnVtbl = RcFnVtbl::zst(on_move as *const c_void);
static PRESS: RcFnVtbl = RcFnVtbl::zst(on_press as *const c_void);

pub fn install(moves: MouseMove) {
   let _ = MOVES.set(moves);
}

#[derive(Clone, Copy, PartialEq)]
struct Open {
   user:   u64,
   anchor: [f32; 4],
   at:     [f32; 2],
}

impl Open {
   fn new(user: u64, anchor: [f32; 4]) -> Self {
      let [left, top, width, height] = anchor;
      let (window, _) = crate::floating_panels::window_size().unwrap_or((left + width, top));
      let x = (left + width / 2.0 - WIDTH / 2.0).clamp(0.0, (window - WIDTH - 6.0).max(0.0));
      let y = if top >= HEIGHT {
         top - HEIGHT
      } else {
         top + height
      };
      Self {
         user,
         anchor,
         at: [x, y],
      }
   }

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

fn preview_for(user: u64) -> Option<(Arc<VoicePreview>, String)> {
   crate::members::MEMBERS
      .lookup(user)?
      .into_iter()
      .find_map(|item| Some((item.voice?, item.text.lines().nth(2)?.to_owned())))
}

fn listen(div: &mut RawDiv, user: u64) -> bool {
   let (Some(moves), Some(interactivity)) = (MOVES.get(), modal::interactivity(div)) else {
      return false;
   };
   // SAFETY: the div owns this live Interactivity. The mouse-move locator
   // validates the listener vector's offset against its size.
   let listeners = unsafe { interactivity.add(moves.listeners) };
   if !gpui::holds_listeners(listeners) {
      return false;
   }
   // SAFETY: the checked vector takes Discord's own push. MOVE is zero-sized,
   // so its nonzero user ID is never dereferenced or freed.
   unsafe {
      gpui::push_listener(
         moves.push,
         listeners.cast(),
         user as *mut u8,
         &raw const MOVE,
      );
   }
   true
}

pub fn attach(div: &mut RawDiv, user: u64) -> bool {
   modal::hooked() && listen(div, user)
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
      let user = data as u64;
      // SAFETY: GPUI passes the live event and Hitbox, with position and
      // bounds at the offsets decoded for this build.
      let ([x, y], bounds) = unsafe {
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
      let [left, top, w, h] = bounds;
      let inside = (left..=left + w).contains(&x) && (top..=top + h).contains(&y);
      let hovered = inside && modal::hovered(hitbox.cast(), window);
      let before = OPEN.get();
      if hovered && user != u64::MAX {
         if !before.is_some_and(|old| {
            old.user == user
               && old
                  .anchor
                  .iter()
                  .zip(bounds)
                  .all(|(a, b)| (a - b).abs() < 0.5)
         }) {
            OPEN.set(Some(Open::new(user, bounds)));
         }
      } else if before.is_some_and(|old| !old.contains(x, y)) {
         OPEN.set(None);
      }
      if before != OPEN.get() {
         modal::refresh_overlays();
      }
   });
}

fn link(card: &VoicePreview) -> String {
   let guild = card
      .guild
      .map_or_else(|| "@me".to_owned(), |id| id.to_string());
   format!("discord://-/channels/{guild}/{}", card.channel)
}

unsafe fn on_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      let Some(open) = OPEN.take() else { return };
      modal::refresh_overlays();
      let Some((preview, _)) = preview_for(open.user) else {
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
   VISIBLE.store(0, Ordering::Relaxed);
   let open = OPEN.get()?;
   let Some((preview, label)) = preview_for(open.user) else {
      OPEN.set(None);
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
   listen(&mut card, u64::MAX);
   card = gpui::push_div(
      card,
      gpui::text_line("In Voice Chat", text, 13.0, Some(700.0))?,
   );
   let mut channel = gpui::text_line(&label, text, 13.0, Some(600.0))?;
   gpui::style_div(&mut channel, |s| {
      s.clip_name_suffix();
      s.set(s.at.mouse_cursor, gpui::CURSOR_POINTING_HAND);
      s.solid_background(color_to_hsla(pal.accent, Some(0.25)));
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(4.0));
   });
   gpui::hover_background(
      &mut channel,
      "sunbird-voice-channel",
      color_to_hsla(pal.accent, Some(0.5)),
   );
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
   VISIBLE.store(open.user, Ordering::Relaxed);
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
   fn channel_links_preserve_the_call_context() {
      let mut card = VoicePreview {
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
