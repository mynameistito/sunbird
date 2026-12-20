use std::cell::RefCell;

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   host::{
      front_user,
      sleep,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      sql_for_front,
   },
   types::Place,
   ui::{
      Action,
      Align,
      Choice,
      Component,
      Dialog,
      DialogSize,
      Image,
      MenuAction,
      MenuTarget,
      Mounted,
      Node,
      Scroll,
      Select,
      SelectEntry,
      Space,
      Stack,
      Text,
      TextStyle,
      UiError,
      add_menu_action,
      dialog_open,
      open_dialog,
      toast,
   },
};

#[derive(Clone, Copy)]
struct Request {
   tag:  u32,
   user: u64,
}

impl Request {
   fn current(self) -> bool {
      LATEST.get() == self.tag && front_user() == Some(self.user)
   }
}

struct Panel {
   request: Request,
   dialog:  Mounted,
   root:    Node,
   pages:   Vec<(&'static str, Node)>,
   active:  usize,
}

thread_local! {
   static MENU: RefCell<Option<Action>> = const { RefCell::new(None) };
   static LATEST: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
   static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn node(component: Component) -> Result<Node, UiError> {
   Node::create(0, &component)
}

fn column() -> Result<Node, UiError> {
   node(Component::Column(Stack {
      gap:   Space::Sm,
      align: Align::Stretch,
      wrap:  false,
   }))
}

fn line(parent: &Node, value: impl Into<String>, style: TextStyle) -> Result<(), UiError> {
   parent.insert(
      &node(Component::Text(Text {
         value: value.into(),
         style,
         color: None,
      }))?,
      None,
   );
   Ok(())
}

fn page(body: &Node) -> Result<Node, UiError> {
   let scroll = node(Component::Scroll(Scroll {
      max_height: Some(390),
      columns:    1,
   }))?;
   scroll.insert(body, None);
   Ok(scroll)
}

// Check the cache's own identity as well as the host's account selection.
const OVERVIEW: &str =
   "SELECT strftime('%d/%m/%Y, %H:%M', ?1, 'unixepoch', 'localtime'), strftime('%d/%m/%Y, %H:%M', \
    nullif(json_extract(CAST(g.v AS TEXT), '$.joined_at_ms'), 0) / 1000, 'unixepoch', \
    'localtime'), json_extract(CAST(g.v AS TEXT), '$.properties'), json_extract(CAST(g.v AS \
    TEXT), '$.member_count'), (SELECT count(*) FROM channels WHERE json_extract(CAST(v AS TEXT), \
    '$.guild_id') = ?2), CASE WHEN json_type(CAST(g.v AS TEXT), '$.roles') = 'array' THEN \
    (SELECT count(*) FROM json_each(CAST(g.v AS TEXT), '$.roles') WHERE \
    CAST(json_extract(value, '$.id') AS TEXT) != ?2) END, json_extract(CAST(g.v AS TEXT), \
    '$.approximate_presence_count') FROM guilds g WHERE g.k = ?3 AND (SELECT \
    CAST(json_extract(CAST(v AS TEXT), '$.id') AS TEXT) FROM meta WHERE k = 'me') = ?4";

const PEOPLE: &str =
   "SELECT json_extract(CAST(r.v AS TEXT), '$.type'), json_extract(CAST(r.v AS TEXT), \
    '$.user_ignored'), coalesce(json_extract(CAST(m.v AS TEXT), '$.nick'), json_extract(CAST(u.v \
    AS TEXT), '$.global_name'), json_extract(CAST(u.v AS TEXT), '$.username'), ltrim(r.k, '0')), \
    r.k, json_extract(CAST(u.v AS TEXT), '$.avatar') FROM relationships r JOIN members m ON m.k = \
    ? || ':' || r.k LEFT JOIN users u ON u.k = r.k WHERE (SELECT CAST(json_extract(CAST(v AS \
    TEXT), '$.id') AS TEXT) FROM meta WHERE k = 'me') = ? ORDER BY 3 COLLATE NOCASE";

fn row() -> Result<Node, UiError> {
   node(Component::Row(Stack {
      gap:   Space::Md,
      align: Align::Center,
      wrap:  false,
   }))
}

fn image(parent: &Node, path: &str, width: u32, height: u32) {
   if let Ok(picture) = node(Component::Image(Image {
      url: format!("https://cdn.discordapp.com/{path}"),
      width,
      height,
   })) {
      parent.insert(&picture, None);
   }
}

#[derive(Clone)]
struct Member {
   name:   String,
   avatar: String,
}

async fn people(key: String, user: u64) -> Option<[Vec<Member>; 3]> {
   let rows = sql_for_front(user, PEOPLE.to_owned(), vec![key, user.to_string()])
      .await
      .inspect_err(|_| write(Level::Warn, "Server Info could not query cached members"))
      .ok()?;
   let mut groups = [Vec::new(), Vec::new(), Vec::new()];
   for row in rows.rows {
      let [kind, ignored, Cell::Text(name), Cell::Text(key), avatar] = row.as_slice() else {
         continue;
      };
      let Ok(id) = key.parse::<u64>() else { continue };
      let avatar = match avatar {
         Cell::Text(hash)
            if !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_') =>
         {
            format!("avatars/{id}/{hash}.webp?size=64")
         },
         _ => format!("embed/avatars/{}.png", (id >> 22) % 6),
      };
      let member = Member {
         name: name.clone(),
         avatar,
      };
      match kind {
         Cell::Integer(1) => groups[0].push(member.clone()),
         Cell::Integer(2) => groups[1].push(member.clone()),
         _ => {},
      }
      if matches!(ignored, Cell::Integer(1)) {
         groups[2].push(member);
      }
   }
   Some(groups)
}

fn member_page(members: &[Member]) -> Result<Node, UiError> {
   let body = node(Component::Column(Stack {
      gap:   Space::Md,
      align: Align::Stretch,
      wrap:  false,
   }))?;
   for member in members {
      let person = row()?;
      image(&person, &member.avatar, 32, 32);
      line(&person, &member.name, TextStyle::Heading)?;
      body.insert(&person, None);
   }
   let note = if members.is_empty() {
      "No cached matches."
   } else {
      "Only members cached by Discord appear here."
   };
   line(&body, note, TextStyle::Muted)?;
   page(&body)
}

fn cell(grid: &Node, label: &str) -> Result<Node, UiError> {
   let field = column()?;
   line(&field, label, TextStyle::Heading)?;
   grid.insert(&field, None);
   Ok(field)
}

async fn show(id: u64, request: Request) -> Result<(), UiError> {
   let tag = request.tag;
   let key = format!("{id:020}");
   let created = (id >> 22) / 1000 + 1_420_070_400;
   let cache = sql_for_front(request.user, OVERVIEW.to_owned(), vec![
      created.to_string(),
      id.to_string(),
      key.clone(),
      request.user.to_string(),
   ])
   .await
   .inspect_err(|_| {
      write(
         Level::Warn,
         "Server Info could not query cached server details",
      )
   })
   .ok()
   .and_then(|rows| rows.rows.into_iter().next());
   if !request.current() {
      return Ok(());
   }
   let Some(cache) = cache else {
      unavailable("Server details are unavailable for this account.");
      return Ok(());
   };
   let cached = match cache.get(2) {
      Some(Cell::Text(data)) => Value::parse(data),
      _ => None,
   };
   let members = people(key, request.user).await;
   if !request.current() {
      return Ok(());
   }
   let field = |name: &str| cached.as_ref()?.get(name);
   let text = |name: &str| field(name)?.text().filter(|s| !s.is_empty());
   let number = |name: &str| field(name)?.unsigned();
   let root = Node::create(
      tag,
      &Component::Column(Stack {
         gap:   Space::Lg,
         align: Align::Stretch,
         wrap:  false,
      }),
   )?;
   let header = row()?;
   if let Ok(icon) = Node::create_server_icon(0, id, 50) {
      header.insert(&icon, None);
   } else if let Some(hash) = text("icon") {
      image(&header, &format!("icons/{id}/{hash}.webp?size=128"), 48, 48);
   }
   let title = column()?;
   line(
      &title,
      text("name").unwrap_or_else(|| "Server Info".into()),
      TextStyle::Heading,
   )?;
   if let Some(description) = text("description") {
      line(&title, description, TextStyle::Body)?;
   }
   header.insert(&title, None);
   root.insert(&header, None);

   let info = column()?;
   if let Some(hash) = text("banner") {
      image(
         &info,
         &format!("banners/{id}/{hash}.webp?size=1024"),
         600,
         160,
      );
   }
   let grid = node(Component::Scroll(Scroll {
      max_height: None,
      columns:    3,
   }))?;
   info.insert(&grid, None);
   let owner = cell(&grid, "Server Owner")?;
   if let Some(user) = number("owner_id") {
      if let Ok(mention) = Node::create_markup(0, &format!("<@{user}>")) {
         owner.insert(&mention, None);
      } else {
         line(&owner, user.to_string(), TextStyle::Body)?;
      }
   } else {
      line(&owner, "-", TextStyle::Body)?;
   }
   let detail = |label: &str, value: Option<String>| {
      line(
         &cell(&grid, label)?,
         value.unwrap_or_else(|| "-".into()),
         TextStyle::Body,
      )
   };
   for (index, label) in ["Created At", "Joined At"].into_iter().enumerate() {
      detail(label, match cache.get(index) {
         Some(Cell::Text(date)) => Some(date.clone()),
         _ => None,
      })?;
   }
   detail(
      "Vanity Link",
      text("vanity_url_code").map(|code| format!("discord.gg/{code}")),
   )?;
   detail("Preferred Locale", text("preferred_locale"))?;
   let verification = number("verification_level")
      .and_then(|n| usize::try_from(n).ok())
      .and_then(|n| ["None", "Low", "Medium", "High", "Highest"].get(n).copied());
   detail("Verification Level", verification.map(str::to_owned))?;
   detail(
      "Server Boosts",
      number("premium_tier").map(|tier| {
         match number("premium_subscription_count") {
            Some(boosts) => format!("{boosts} (Level {tier})"),
            None => format!("Level {tier}"),
         }
      }),
   )?;
   let count = |index: usize| {
      match cache.get(index) {
         Some(Cell::Integer(n)) => Some(n.to_string()),
         _ => None,
      }
   };
   detail("Channels", count(4))?;
   detail("Roles", count(5))?;
   let mut summary = Vec::new();
   if let Some(n) = count(3) {
      let unit = if n == "1" { "member" } else { "members" };
      summary.push(format!("{n} {unit}"));
   }
   if let Some(n) = count(6) {
      summary.push(format!("~{n} online"));
   }
   summary.push(format!("ID {id}"));
   line(&info, summary.join("   ·   "), TextStyle::Muted)?;
   let mut pages = vec![("Server Info", page(&info)?)];
   let mut entries = vec![SelectEntry {
      value: "Server Info".into(),
      label: "Server Info".into(),
   }];
   if let Some(groups) = members {
      for (name, members) in ["Friends", "Blocked Users", "Ignored Users"]
         .into_iter()
         .zip(groups)
      {
         pages.push((name, member_page(&members)?));
         let label = if members.is_empty() {
            name.to_owned()
         } else {
            format!("{name} ({})", members.len())
         };
         entries.push(SelectEntry {
            value: name.into(),
            label,
         });
      }
   } else {
      line(&info, "Member lists unavailable.", TextStyle::Muted)?;
   }
   if entries.len() > 1 {
      let tabs = Select {
         entries,
         selected: Some("Server Info".into()),
      };
      let control = Node::create_tabs(tag, &tabs)?;
      root.insert(&control, None);
   }
   root.insert(&node(Component::Divider)?, None);
   root.insert(&pages[0].1, None);
   let footer = row()?;
   if !request.current() {
      return Ok(());
   }
   let dialog = open_dialog(
      &Dialog {
         title:    String::new(),
         subtitle: None,
         size:     DialogSize::Large,
      },
      &root,
      Some(&footer),
   )?;
   PANEL.set(Some(Panel {
      request,
      dialog,
      root,
      pages,
      active: 0,
   }));
   Ok(())
}

fn unavailable(message: &str) {
   PANEL.set(None);
   write(Level::Warn, message);
   toast(message);
}

struct ServerInfo;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   description: "Right-click a server to see its details and cached friends, blocked and ignored members",
   version: "1.0.0",
   author: "mynameistito, original idea by Ven and Nuckyz from Vencord (ServerInfo)",
)]
impl Plugin for ServerInfo {
   async fn init() -> Result<(), String> {
      let action = MenuAction {
         row:         Choice {
            label:  "Server Info".into(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      };
      MENU.set(Some(
         add_menu_action(0, MenuTarget::Guild, &action)
            .map_err(|err| format!("Server menu unavailable: {}", err.name()))?,
      ));
      Ok(())
   }

   async fn menu_action(_tag: u32, _child: Option<u32>, _target: MenuTarget, id: u64) {
      // Reserve the dialog tag before yielding so the latest click wins.
      let tag = LATEST.get().wrapping_add(1);
      LATEST.set(tag);
      let Some(user) = front_user() else {
         unavailable("Server Info could not identify the active account.");
         return;
      };
      let request = Request { tag, user };
      if let Err(err) = show(id, request).await
         && request.current()
      {
         unavailable(&format!("Could not open Server Info: {}", err.name()));
      }
      // Keep checking in the mounting task. A full host queue can drop a deferred callback.
      while let Some(open) = PANEL.with_borrow(|panel| {
         let current = panel.as_ref().filter(|p| p.request.tag == tag)?;
         Some(dialog_open(&current.dialog))
      }) {
         if !open || front_user() != Some(user) {
            PANEL.set(None);
            return;
         }
         sleep(250).await;
      }
   }

   async fn account_switched(_user: u64) {
      // A queued switch may already have been superseded.
      let front = front_user();
      PANEL.with_borrow_mut(|panel| {
         panel.take_if(|panel| Some(panel.request.user) != front);
      });
   }

   async fn ui_event(tag: u32, event: Event, _place: Place) {
      PANEL.with_borrow_mut(|current| {
         let Some(panel) = current.as_mut().filter(|panel| panel.request.tag == tag) else {
            return;
         };
         if front_user() != Some(panel.request.user) {
            *current = None;
            return;
         }
         match event {
            Event::Dismissed => *current = None,
            Event::Input(value) => {
               if let Some(next) = panel.pages.iter().position(|(name, _)| *name == value)
                  && next != panel.active
               {
                  panel.root.remove(&panel.pages[panel.active].1);
                  panel.root.insert(&panel.pages[next].1, None);
                  panel.active = next;
               }
            },
            _ => {},
         }
      });
   }
}
