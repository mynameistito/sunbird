use std::{
   cell::RefCell,
   collections::{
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
   stores::{
      Cell,
      sql_front,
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
   Retry,
}

const RED: u32 = 0xFFF2_3F43;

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
struct State {
   hooks:      Vec<Subscription>,
   calls:      HashMap<u64, Call>,
   avatars:    HashMap<u64, String>,
   names:      HashMap<u64, String>,
   changed:    HashSet<u64>,
   account:    Option<u64>,
   retry:      Option<u64>,
   generation: u64,
   latest:     HashMap<u64, u64>,
   desktop:    bool,
   members:    Option<Decorator>,
   headers:    Option<Decorator>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

fn data_uri(png: &[u8]) -> String {
   format!("data:image/png;base64,{}", STANDARD.encode(png))
}

impl State {
   fn select_account(&mut self, account: Option<u64>) {
      if self.account != account {
         self.account = account;
         self.names.clear();
         self.avatars.clear();
         self.latest.clear();
         self.calls.clear();
         self.retry = None;
         self.changed.clear();
         self.invalidate(None);
      }
   }

   fn retry_channels(&mut self, generation: u64, channels: impl IntoIterator<Item = u64>) {
      self.changed.extend(channels);
      if !self.changed.is_empty() && self.retry.is_none() {
         self.retry = Some(generation);
         defer(Hook::Retry.into(), generation);
      }
   }

   fn invalidate(&self, user: Option<u64>) {
      for decorator in [&self.members, &self.headers].into_iter().flatten() {
         decorator.invalidate(user);
      }
   }

   fn track(&mut self, user: u64, call: Option<Call>) {
      let before = match call {
         Some(call) => self.calls.insert(user, call),
         None => self.calls.remove(&user),
      };
      if before != call {
         self.invalidate(Some(user));
         if before.map(|c| c.channel) != call.map(|c| c.channel) {
            self
               .changed
               .extend(before.into_iter().chain(call).map(|c| c.channel));
         }
      }
   }

   fn refresh_members(&self, channels: &HashSet<u64>) {
      for members in [&self.members, &self.headers].into_iter().flatten() {
         for (&user, call) in &self.calls {
            if channels.contains(&call.channel) {
               members.invalidate(Some(user));
            }
         }
      }
   }

   fn tooltip(&self, call: Call) -> Option<String> {
      let fallback = if call.guild.is_some() {
         "Voice channel"
      } else {
         "Private call"
      };
      let channel = self
         .names
         .get(&call.channel)
         .map_or(fallback, String::as_str);
      // Keep the channel visible when the server would fill the link.
      let label = match call.guild.and_then(|id| self.names.get(&id)) {
         Some(server) if server.chars().count() + channel.chars().count() <= 26 => {
            format!("{server}  ›  {channel}")
         },
         _ => channel.to_owned(),
      };
      let mut users = self
         .calls
         .iter()
         .filter(|(_, other)| other.channel == call.channel)
         .map(|(&user, _)| user)
         .collect::<Vec<_>>();
      users.sort_unstable_by_key(|user| {
         let name = self.names.get(user);
         (name.is_none(), name, *user)
      });
      let count = users.len();
      users.truncate(8);
      let participants = users
         .iter()
         .map(|&user| (user, self.avatars.get(&user).cloned()))
         .collect::<Vec<_>>();
      if !voice_preview(
         self.account?,
         call.guild,
         call.channel,
         &label,
         &participants,
         u32::try_from(count).unwrap_or(u32::MAX),
      ) {
         return None;
      }
      let mut label = format!("In Voice Chat\n{label}");
      let people = users
         .iter()
         .filter_map(|user| self.names.get(user).map(String::as_str))
         .collect::<Vec<_>>();
      label.push('\n');
      if people.is_empty() {
         label.push_str(&format!(
            "{count} {}",
            if count == 1 {
               "participant"
            } else {
               "participants"
            }
         ));
      } else {
         label.push_str(&people.join(", "));
         if count > people.len() {
            label.push_str(&format!(" +{}", count - people.len()));
         }
      }
      Some(label)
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

/// Resolve only active calls, off the render path. Cache keys are padded
/// snowflakes.
async fn refresh() {
   if !STATE.with_borrow(|state| state.desktop) {
      STATE.with_borrow_mut(|state| state.changed.clear());
      return;
   }
   let Some(account) = STATE.with_borrow(|state| state.account) else {
      return;
   };
   let (mut changed, requested, generation) = STATE.with_borrow_mut(|state| {
      state.retry = None;
      let changed = std::mem::take(&mut state.changed);
      if changed.is_empty() {
         return (changed, Vec::new(), state.generation);
      }
      state.refresh_members(&changed);
      let mut active = HashSet::new();
      let mut requested = HashSet::new();
      for (&user, call) in &state.calls {
         active.extend([user, call.channel]);
         active.extend(call.guild);

         if changed.contains(&call.channel) {
            requested.insert((user, 0));
            requested.insert((call.channel, call.guild.unwrap_or(0)));
            if let Some(guild) = call.guild {
               requested.insert((guild, 0));
            }
         }
      }
      state.avatars.retain(|id, _| active.contains(id));
      state.names.retain(|id, _| active.contains(id));
      state.latest.retain(|id, _| active.contains(id));
      state.generation = state.generation.wrapping_add(1);
      for &(id, _) in &requested {
         state.latest.insert(id, state.generation);
      }
      (
         changed,
         requested.into_iter().collect::<Vec<_>>(),
         state.generation,
      )
   });
   let mut renamed = HashSet::new();
   for batch in requested.chunks(100) {
      let keys = batch
         .iter()
         .map(|(id, _)| format!("'{id:020}'"))
         .collect::<Vec<_>>()
         .join(",");
      let channels = batch
         .iter()
         .map(|(id, guild)| format!("'{guild:020}:{id:020}'"))
         .collect::<Vec<_>>()
         .join(",");
      let query = format!(
         "SELECT k, coalesce(json_extract(CAST(v AS TEXT), '$.global_name'), json_extract(CAST(v \
          AS TEXT), '$.username')), json_extract(CAST(v AS TEXT), '$.avatar') FROM users WHERE k \
          IN ({keys}) UNION ALL SELECT k, json_extract(CAST(v AS TEXT), '$.properties.name'), \
          NULL FROM guilds WHERE k IN ({keys}) UNION ALL SELECT substr(k,-20), \
          json_extract(CAST(v AS TEXT), '$.name'), NULL FROM channels WHERE k IN ({channels}) OR \
          k IN ({keys})"
      );
      // Retry transient store failures even if no other voice event arrives.
      // Stop early when every requested id left or has a newer lookup.
      let mut result = sql_front(account, query.clone(), Vec::new()).await;
      for delay in [100, 400, 1000] {
         if result.is_ok() {
            break;
         }
         sleep(delay).await;
         if !STATE.with_borrow(|state| {
            batch
               .iter()
               .any(|(id, _)| state.latest.get(id) == Some(&generation))
         }) {
            break;
         }
         result = sql_front(account, query.clone(), Vec::new()).await;
      }
      if current_user() != Some(account) {
         return;
      }
      let Ok(rows) = result else {
         // Cached rows may never render again. Coalesce failed batches
         // into one timer, retired by a new refresh or account switch.
         STATE.with_borrow_mut(|state| {
            if batch.iter().any(|(id, _)| state.latest.get(id) == Some(&generation)) {
               state.retry_channels(generation, changed.iter().copied());
            }
         });
         continue;
      };
      STATE.with_borrow_mut(|state| {
         // A successful SELECT can precede the cache write. Only require
         // user rows, since DMs and unnamed channels need not have names.
         let mut missing = batch.iter().filter_map(|&(id, _)| {
            (state.calls.contains_key(&id) && state.latest.get(&id) == Some(&generation)).then_some(id)
         }).collect::<HashSet<_>>();
         for row in rows.rows {
            if let [Cell::Text(key), Cell::Text(name), avatar] = row.as_slice()
               && let Ok(id) = key.parse()
               && state.latest.get(&id) == Some(&generation)
               && !name.trim().is_empty()
            {
               missing.remove(&id);
               if let Cell::Text(hash) = avatar {
                  state.avatars.insert(id, hash.clone());
               } else {
                  state.avatars.remove(&id);
               }
               let name = name
                  .split_whitespace()
                  .collect::<Vec<_>>()
                  .join(" ")
                  .chars()
                  .take(48)
                  .collect::<String>();
               if state.names.get(&id) != Some(&name) {
                  state.names.insert(id, name);
                  renamed.insert(id);
               }
            }
         }
         if !missing.is_empty() {
            let channels = missing.iter().map(|id| state.calls[id].channel).collect::<Vec<_>>();
            state.retry_channels(generation, channels);
         }
      });
   }
   if !requested.is_empty() {
      STATE.with_borrow(|state| {
         changed.extend(
            state
               .calls
               .values()
               .filter(|call| call.guild.is_some_and(|id| renamed.contains(&id)))
               .map(|call| call.channel),
         );
         state.refresh_members(&changed);
      });
   }
}

struct VoiceIndicator;

#[sunbird_sdk::plugin(
   grants: [gateway],
   description: "Shows a speaker icon next to the name of anyone in a voice channel you can see",
   version: "0.3.10",
   min_sunbird: "2026.12.22.0613",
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
      if STATE.with_borrow(|state| state.desktop) {
         let Some(account) = payload.foreground_account() else {
            // An unattributed reconnect snapshot cannot repopulate guild
            // calls, but the old snapshot is no longer safe to advertise.
            if tag == Hook::Supplemental && !payload.has_source_store() {
               STATE.with_borrow_mut(|state| state.end(|call| call.guild.is_some()));
            }
            return;
         };
         // The first event can beat the switch notification.
         STATE.with_borrow_mut(|state| state.select_account(Some(account)));
      }
      let json = payload.json();
      STATE.with_borrow_mut(|state| {
         match tag {
            Hook::Voice | Hook::Guild | Hook::Batch | Hook::CallCreate => state.read(&json, None),
            Hook::Supplemental => {
               // Every server's calls as of login, so it replaces what a
               // reconnect missed.
               state.end(|call| call.guild.is_some());
               state.read(&json, None);
            },
            Hook::Passive => {
               // Voice changes in servers that are not open, as deltas.
               let Some(guild) = id(&json, "guild_id") else {
                  return;
               };
               for voice in items(&json, "updated_voice_states") {
                  if let Some(user) = id(&voice, "user_id") {
                     state.track(user, call(&voice, Some(guild)));
                  }
               }
               for user in items(&json, "removed_voice_states") {
                  if let Some(user) = user.unsigned()
                     && state
                        .calls
                        .get(&user)
                        .is_some_and(|call| call.guild == Some(guild))
                  {
                     state.track(user, None);
                  }
               }
            },
            // An outage marks a guild or call unavailable while it goes on.
            Hook::GuildLeave if !unavailable(&json) => {
               if let Some(guild) = id(&json, "id") {
                  state.end(|call| call.guild == Some(guild));
               }
            },
            Hook::CallDelete if !unavailable(&json) => {
               if let Some(channel) = id(&json, "channel_id") {
                  state.end(|call| call.channel == channel);
               }
            },
            _ => {},
         }
      });
      refresh().await;
   }

   async fn deferred(tag: Hook, generation: u64) {
      if tag != Hook::Retry {
         return;
      }
      sleep(5000).await;
      let pending = STATE.with_borrow(|state| {
         state.retry == Some(generation) && state.account == current_user()
      });
      if pending {
         refresh().await;
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      let (call, tooltip) = STATE.with_borrow_mut(|state| {
         let call = *state.calls.get(&id)?;
         // A retained row can draw before the account callback arrives.
         if state.desktop {
            let account = current_user();
            if state.account != account {
               state.select_account(account);
               return None;
            }
         }
         let tooltip = if state.desktop {
            state.tooltip(call).filter(|_| tag == Hook::MemberList)
         } else {
            None
         };
         Some((call, tooltip))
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
            text: tooltip.map_or_else(|| text.to_owned(), |label| format!("{text}\n{label}")),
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
