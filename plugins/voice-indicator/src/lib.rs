use std::{
   cell::RefCell,
   collections::{
      BTreeSet,
      HashMap,
      HashSet,
   },
   sync::LazyLock,
};

use base64::{
   Engine,
   engine::general_purpose::STANDARD,
};
use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      current_user,
      defer,
      now,
      running_on,
      sleep,
   },
   json::{
      Kind,
      Value,
   },
   log::{
      Level,
      write,
   },
   types::Platform,
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      decorate,
      voice_preview,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "memberList",
      title = "Show in the member list",
      description = "Next to each member's name, and in the DM list",
      default = true
   )]
   member_list:     bool,
   #[setting(
      key = "messageHeaders",
      title = "Show in message headers",
      description = "Next to each author's name",
      default = true
   )]
   message_headers: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Voice,
   Guild,
   GuildLeave,
   Supplemental,
   Batch,
   Passive,
   CallCreate,
   CallDelete,
   MemberList,
   MessageHeaders,
   Recheck,
}

const RED: u32 = 0xFFF2_3F43;
const RECHECK_MS: u32 = 1500;

#[derive(Clone, Copy)]
enum Look {
   Speaker,
   Muted,
   Deafened,
}

const SVGS: [&str; 3] = [
   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 8v8a4.5 4.5 0 0 0 2.5-4zM14 3.2v2.1a7 7 0 0 1 0 13.4v2.1a9 9 0 0 0 0-17.6z"/></svg>"#,
   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 14c1.66 0 2.99-1.34 2.99-3L15 5c0-1.66-1.34-3-3-3S9 3.34 9 5v6c0 1.66 1.34 3 3 3zm5.3-3c0 3-2.54 5.1-5.3 5.1S6.7 14 6.7 11H5c0 3.41 2.72 6.23 6 6.72V21h2v-3.28c3.28-.48 6-3.3 6-6.72h-1.7z M3.2 4.6 19.4 20.8 20.8 19.4 4.6 3.2z"/></svg>"#,
   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 1c-4.97 0-9 4.03-9 9v7c0 1.66 1.34 3 3 3h3v-8H5v-2c0-3.87 3.13-7 7-7s7 3.13 7 7v2h-4v8h3c1.66 0 3-1.34 3-3v-7c0-4.97-4.03-9-9-9z M3.2 4.6 19.4 20.8 20.8 19.4 4.6 3.2z"/></svg>"#,
];

/// Phones draw no SVG, so they show these.
static PNGS: LazyLock<[String; 3]> = LazyLock::new(|| {
   [
      data_uri(include_bytes!("asset/speaker.png")),
      data_uri(include_bytes!("asset/muted.png")),
      data_uri(include_bytes!("asset/deafened.png")),
   ]
});

#[derive(Clone, Copy, PartialEq, Eq)]
struct Call {
   guild:    Option<u64>,
   channel:  u64,
   muted:    bool,
   deafened: bool,
}

#[derive(Default)]
struct Roster {
   calls:    HashMap<u64, Call>,
   channels: HashMap<u64, BTreeSet<u64>>,
   changed:  HashSet<u64>,
   moved:    HashSet<u64>,
}

#[derive(Default)]
struct State {
   hooks:   Vec<Subscription>,
   rosters: HashMap<Option<u64>, Roster>,
   refused: HashSet<(u64, bool)>,
   retry_at: u64,
   account: Option<u64>,
   desktop: bool,
   members: Option<Decorator>,
   headers: Option<Decorator>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn data_uri(png: &[u8]) -> String {
   format!("data:image/png;base64,{}", STANDARD.encode(png))
}

impl Roster {
   fn apply_event(&mut self, tag: Hook, json: &Value) {
      match tag {
         Hook::Voice | Hook::Guild | Hook::Batch | Hook::CallCreate => self.read(json, None),
         Hook::Supplemental => {
            // Every server's calls as of login, so it replaces what a
            // reconnect missed.
            self.end(|call| call.guild.is_some());
            self.read(json, None);
         },
         Hook::Passive => {
            // Voice changes in servers that are not open, as deltas.
            let Some(guild) = id(json, "guild_id") else {
               return;
            };
            for voice in items(json, "updated_voice_states") {
               if let Some(user) = id(&voice, "user_id") {
                  self.track(user, call(&voice, Some(guild)));
               }
            }
            for user in items(json, "removed_voice_states") {
               if let Some(user) = user.unsigned()
                  && self
                     .calls
                     .get(&user)
                     .is_some_and(|call| call.guild == Some(guild))
               {
                  self.track(user, None);
               }
            }
         },
         // An outage marks a guild or call unavailable while it goes on.
         Hook::GuildLeave if !unavailable(json) => {
            if let Some(guild) = id(json, "id") {
               self.end(|call| call.guild == Some(guild));
            }
         },
         Hook::CallDelete if !unavailable(json) => {
            if let Some(channel) = id(json, "channel_id") {
               self.end(|call| call.channel == channel);
            }
         },
         _ => {},
      }
   }

   fn track(&mut self, user: u64, call: Option<Call>) {
      let before = match call {
         Some(call) => self.calls.insert(user, call),
         None => self.calls.remove(&user),
      };
      if before == call {
         return;
      }
      self.changed.insert(user);
      if before.map(|c| c.channel) == call.map(|c| c.channel) {
         return;
      }
      if let Some(old) = before {
         self.moved.insert(old.channel);
         if let Some(users) = self.channels.get_mut(&old.channel) {
            users.remove(&user);
            if users.is_empty() {
               self.channels.remove(&old.channel);
            }
         }
      }
      if let Some(new) = call {
         self.moved.insert(new.channel);
         self.channels.entry(new.channel).or_default().insert(user);
      }
   }

   fn end(&mut self, ended: impl Fn(&Call) -> bool) {
      let gone = self
         .calls
         .iter()
         .filter(|(_, call)| ended(call))
         .map(|(&user, _)| user)
         .collect::<Vec<_>>();
      for user in gone {
         self.track(user, None);
      }
   }

   /// Reads voice states wherever a payload carries them: a bare state, a
   /// `voice_states` list, a list of either, or a `guilds` list of those.
   fn read(&mut self, json: &Value, guild: Option<u64>) {
      match json.kind() {
         Kind::Array => {
            for item in json.items() {
               self.read(&item, guild);
            }
         },
         Kind::Object => {
            let guild = id(json, "guild_id").or_else(|| id(json, "id")).or(guild);
            if let Some(user) = id(json, "user_id") {
               self.track(user, call(json, guild));
            }
            if let Some(states) = json.get("voice_states") {
               self.read(&states, guild);
            }
            if let Some(guilds) = json.get("guilds") {
               self.read(&guilds, None);
            }
         },
         _ => {},
      }
   }
}

impl State {
   fn recheck(&mut self) {
      for (user, _) in std::mem::take(&mut self.refused) {
         self.invalidate(Some(user));
      }
   }

   fn invalidate(&self, user: Option<u64>) {
      for decorator in [&self.members, &self.headers].into_iter().flatten() {
         decorator.invalidate(user);
      }
   }

   fn select_account(&mut self, account: Option<u64>) {
      if self.desktop && self.account != account {
         self.account = account;
         self.refused.clear();
         self.invalidate(None);
      }
   }

   fn show(&mut self, place: Hook, enabled: bool) {
      let (slot, decoration) = match place {
         Hook::MemberList => (&mut self.members, Decoration::MemberName),
         _ => (&mut self.headers, Decoration::AuthorName),
      };
      if !enabled {
         *slot = None;
      } else if slot.is_none() {
         match decorate(place.into(), decoration.name(), 0) {
            Ok(decorator) => *slot = Some(decorator),
            Err(err) => {
               write(
                  Level::Warn,
                  &format!("{} icons are off: {err:?}", decoration.name()),
               );
            },
         }
      }
   }
}

fn id(json: &Value, key: &str) -> Option<u64> {
   json.get(key)?.unsigned()
}

fn items(json: &Value, key: &str) -> Vec<Value> {
   json.get(key).map(|list| list.items()).unwrap_or_default()
}

/// The call a voice state reports, none once it leaves its channel.
fn call(state: &Value, guild: Option<u64>) -> Option<Call> {
   let flag = |key: &str| {
      state
         .get(key)
         .and_then(|flag| flag.boolean())
         .unwrap_or(false)
   };
   Some(Call {
      guild,
      channel: id(state, "channel_id")?,
      muted: flag("self_mute") || flag("mute"),
      deafened: flag("self_deaf") || flag("deaf"),
   })
}

fn unavailable(json: &Value) -> bool {
   json.get("unavailable").and_then(|flag| flag.boolean()) == Some(true)
}

struct VoiceIndicator;

#[sunbird_sdk::plugin(
   grants: [gateway],
   description: "Shows a speaker icon next to the name of anyone in a voice channel you can see",
   version: "0.3.14",
   min_sunbird: "2026.12.31.0825",
   author: "Renan Giuliasse, amaanq",
   tags: Hook,
   settings: Options,
)]
impl Plugin for VoiceIndicator {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut hooks = vec![subscribe(
         Hook::Voice.into(),
         Event::VoiceStateUpdate.name(),
         all,
      )?];
      // The rest only add starting points and cleanup, and some builds lack
      // them.
      for (hook, event) in [
         (Hook::Supplemental, Event::ReadySupplemental.name()),
         (Hook::Guild, Event::GuildCreate.name()),
         (Hook::GuildLeave, Event::GuildDelete.name()),
         (Hook::Batch, Event::VoiceStateUpdateBatch.name()),
         (Hook::Passive, Event::PassiveUpdateV2.name()),
         (Hook::CallCreate, Event::CallCreate.name()),
         (Hook::CallDelete, Event::CallDelete.name()),
      ] {
         match subscribe(hook.into(), event, all) {
            Ok(subscription) => hooks.push(subscription),
            Err(err) => write(Level::Warn, &format!("{event} is not tracked: {err:?}")),
         }
      }
      let options = Options::load();
      STATE.with_borrow_mut(|state| {
         state.desktop = !matches!(running_on(), Platform::Android | Platform::Ios);
         state.hooks = hooks;
         state.show(Hook::MemberList, options.member_list);
         state.show(Hook::MessageHeaders, options.message_headers);
      });
      Ok(())
   }

   async fn account_switched(user: u64) {
      if current_user() == Some(user) {
         STATE.with_borrow_mut(|state| state.select_account(Some(user)));
      }
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      STATE.with_borrow_mut(|state| {
         // A full callback queue can drop the deferred wakeup.
         if !state.refused.is_empty() && now() >= state.retry_at {
            state.recheck();
         }
         let owner = if state.desktop {
            // A session snapshot without a known source cannot clear another
            // client's calls.
            let Some(account) = payload.source_account() else {
               return;
            };
            state.select_account(current_user());
            Some(account)
         } else {
            None
         };
         let roster = state.rosters.entry(owner).or_default();
         roster.apply_event(tag, &json);
         // Batch changes so a snapshot invalidates each affected row only once.
         if state.desktop && owner == state.account {
            for channel in roster.moved.drain() {
               if let Some(users) = roster.channels.get(&channel) {
                  roster.changed.extend(users);
               }
            }
         }
         roster.moved.clear();
         if owner == state.account {
            for user in std::mem::take(&mut roster.changed) {
               state.invalidate(Some(user));
            }
         } else {
            roster.changed.clear();
         }
      });
   }

   async fn deferred(tag: Hook, id: u64) {
      if tag == Hook::Recheck {
         sleep(RECHECK_MS).await;
         STATE.with_borrow_mut(|state| {
            if state.retry_at == id {
               state.recheck();
            }
         });
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      let call = STATE.with_borrow_mut(|state| {
         if state.desktop && state.rosters.values().any(|r| r.calls.contains_key(&id)) {
            state.select_account(current_user());
         }
         let roster = state.rosters.get(&state.account)?;
         let call = *roster.calls.get(&id)?;
         if !state.desktop {
            return Some(call);
         }
         let users = roster.channels.get(&call.channel)?;
         let visible = users.iter().take(8).copied().collect::<Vec<_>>();
         let accepted = voice_preview(
            state.account?,
            call.guild,
            call.channel,
            &visible,
            u32::try_from(users.len()).unwrap_or(u32::MAX),
         );
         let key = (id, tag == Hook::MemberList);
         if accepted {
            state.refused.remove(&key);
         } else {
            let at = now();
            if state.refused.is_empty() || at >= state.retry_at {
               state.retry_at = at.saturating_add(u64::from(RECHECK_MS));
               defer(Hook::Recheck.into(), state.retry_at);
            }
            state.refused.insert(key);
         }
         Some(call)
      })?;
      // Discord shows deafened over muted.
      let (look, color, text) = if call.deafened {
         (Look::Deafened, Some(RED), "\u{1F507}")
      } else if call.muted {
         (Look::Muted, Some(RED), "\u{1F507}")
      } else {
         (Look::Speaker, None, "\u{1F50A}")
      };
      // Header leaves get the full name line height. Inset the drawing
      // without changing that box, so the baseline and hit area stay put.
      let svg = SVGS[look as usize];
      let art = if tag == Hook::MessageHeaders {
         svg.replace("0 0 24 24", "-5 -5 34 34")
      } else {
         svg.to_owned()
      };
      Some(Rendered {
         pieces: vec![Piece {
            text: text.to_owned(),
            color,
            icons: vec![Glyph {
               art: GlyphArt::Svg(art),
               color,
               uri: Some(PNGS[look as usize].clone()),
            }],
         }],
         tint:   None,
      })
   }

   async fn setting_changed(key: OptionsKey, options: Options) {
      STATE.with_borrow_mut(|state| {
         match key {
            OptionsKey::MemberList => state.show(Hook::MemberList, options.member_list),
            OptionsKey::MessageHeaders => state.show(Hook::MessageHeaders, options.message_headers),
         }
      });
   }
}
