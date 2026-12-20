//! Read-only SQL over Phoenix's cache, `<files>/store/<account>/cache.sqlite`.
//!
//! Phoenix tables share `(k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL)`
//! (`WITHOUT ROWID` on `meta`, `guilds`, and `channels`; rowid on `messages` in
//! Desktop `2.0.101321`), and the platform runs the query.

#[cfg(all(feature = "sqlite", unix))] mod snapshot;
use std::{
   env,
   fs,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      PoisonError,
   },
};

#[cfg(feature = "sqlite")]
use rusqlite::{
   Connection,
   OpenFlags,
   params_from_iter,
   types::ValueRef,
};
use serde::{
   Serialize,
   Serializer,
   ser::{
      SerializeMap,
      SerializeSeq,
   },
};

/// Keeps a careless `select *` from copying a whole message table into JS.
pub const ROW_LIMIT: usize = 10_000;

/// One column of one row.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Cell {
   Null,
   Integer(i64),
   Float(f64),
   Text(String),
   Blob(Vec<u8>),
}

impl Cell {
   /// The text of a string column, or of a BLOB holding UTF-8, which is how
   /// Phoenix stores its JSON values.
   #[must_use]
   pub fn text(&self) -> Option<&str> {
      match self {
         Self::Text(text) => Some(text),
         Self::Blob(bytes) => str::from_utf8(bytes).ok(),
         Self::Null | Self::Integer(_) | Self::Float(_) => None,
      }
   }
}

/// A query result. Serializes as an array of objects keyed by column name.
pub struct Rows {
   pub columns: Vec<String>,
   pub rows:    Vec<Vec<Cell>>,
}

impl Rows {
   /// The `column` of the first row.
   #[must_use]
   pub fn first(&self, column: &str) -> Option<&Cell> {
      let at = self.columns.iter().position(|name| name == column)?;
      self.rows.first()?.get(at)
   }
}

impl Serialize for Rows {
   fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
      struct Row<'a>(&'a [String], &'a [Cell]);

      impl Serialize for Row<'_> {
         fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(self.0.len()))?;
            for (name, cell) in self.0.iter().zip(self.1) {
               map.serialize_entry(name, cell)?;
            }
            map.end()
         }
      }

      let mut seq = serializer.serialize_seq(Some(self.rows.len()))?;
      for row in &self.rows {
         seq.serialize_element(&Row(&self.columns, row))?;
      }
      seq.end()
   }
}

#[derive(Debug, flub::Error)]
pub enum StoreError {
   #[error("no Phoenix store under {dir}")]
   Missing { dir: PathBuf },
   #[error("{message}")]
   Sql { message: String },
   #[error("phoenix has not started")]
   NotStarted,
   #[error(transparent)]
   Backend(Box<dyn std::error::Error + Send + Sync>),
}

/// The cache of the account Phoenix shows.
///
/// Desktop keeps every signed-in account syncing, so the newest write can be
/// any of them: [`front_account`] names the one in front. Otherwise, the
/// account written to last.
pub fn database(files: &Path) -> Result<PathBuf, StoreError> {
   cache_of(files, front_account(files).as_deref())
}

/// The cache of every account Phoenix keeps one for, signed in or not. No
/// store directory has none; one that can't be read is an error, so a caller
/// never takes an unread cache for an empty one.
pub fn caches(files: &Path) -> Result<Vec<PathBuf>, StoreError> {
   let dir = files.join("store");
   let entries = match fs::read_dir(&dir) {
      Ok(entries) => entries,
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
      Err(err) => return Err(StoreError::Backend(Box::new(err))),
   };
   let mut caches = Vec::new();
   for entry in entries {
      let account = entry
         .map_err(|err| StoreError::Backend(Box::new(err)))?
         .path();
      // Only an account's directory holds a cache; a file beside them would
      // only fail the probe below.
      match fs::metadata(&account) {
         Ok(meta) if meta.is_dir() => {},
         Ok(_) => continue,
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
         Err(err) => return Err(StoreError::Backend(Box::new(err))),
      }
      let path = account.join("cache.sqlite");
      match fs::metadata(&path) {
         Ok(meta) if meta.is_file() => caches.push(path),
         Ok(_) => {},
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => {},
         Err(err) => return Err(StoreError::Backend(Box::new(err))),
      }
   }
   Ok(caches)
}

fn cache_of(files: &Path, front: Option<&str>) -> Result<PathBuf, StoreError> {
   let dir = files.join("store");
   if let Some(path) = front
      .map(|id| dir.join(id).join("cache.sqlite"))
      .filter(|path| path.is_file())
   {
      return Ok(path);
   }
   fs::read_dir(&dir)
      .into_iter()
      .flatten()
      .filter_map(Result::ok)
      .map(|entry| entry.path().join("cache.sqlite"))
      .filter_map(|path| Some((fs::metadata(&path).ok()?.modified().ok()?, path)))
      .max()
      .map(|(_, path)| path)
      .ok_or(StoreError::Missing { dir })
}

/// The account Desktop runs.
///
/// `desktop.main_account` follows the switcher, while 2.0.101321 on Windows
/// leaves `session.json` naming the account it started with. It counts only
/// while a client of that account runs ([`crate::Platform::runs_account`]),
/// since Desktop also leaves it naming an account it no longer runs, such as
/// one whose token is gone. Otherwise `session.json`'s user, which Desktop on
/// Windows moves into `%APPDATA%\DiscordPhoenix` and keeps in the data root
/// on a run that can't, so the newer copy wins.
#[must_use]
pub fn front_account(files: &Path) -> Option<String> {
   resolve_front(files, None)
}

/// A running account selected by the switcher, or a session only when
/// Discord runs that client alone. Conflicting switcher selections fail closed.
#[must_use]
pub fn verified_front_user(files: &Path) -> Option<u64> {
   let platform = crate::platform()?;
   let only = |id: &str| id.parse().is_ok_and(|user| platform.only_account(user));
   resolve_front(files, Some(&only))?.parse().ok()
}

fn resolve_front(files: &Path, only: Option<&dyn Fn(&str) -> bool>) -> Option<String> {
   let explicit = env::var_os("LIBDISCORD_ROAMING_DIR")
      .filter(|dir| !dir.is_empty())
      .map(PathBuf::from);
   // Discord's own Stable, PTB and Canary installs share the default roaming
   // folder, so its prefs count only for the install it belongs to.
   let own = explicit.is_some()
      || env::var_os("LOCALAPPDATA")
         .filter(|dir| !dir.is_empty())
         .is_some_and(|dir| files == PathBuf::from(dir).join("DiscordPhoenix"));
   let roaming = explicit.or_else(|| {
      cfg!(windows)
         .then(|| env::var_os("APPDATA"))
         .flatten()
         .filter(|dir| !dir.is_empty())
         .map(|dir| PathBuf::from(dir).join("DiscordPhoenix"))
   });
   front_in(
      files,
      roaming.as_deref(),
      own,
      |user| crate::platform().is_some_and(|platform| platform.runs_account(user)),
      only,
   )
}

/// [`front_account`] from `files` and `roaming`, whose prefs count when `own`.
fn front_in(
   files: &Path,
   roaming: Option<&Path>,
   own: bool,
   runs: impl Fn(u64) -> bool,
   only: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
   #[derive(serde::Deserialize)]
   struct Session {
      user_id: String,
   }

   #[derive(serde::Deserialize)]
   struct Prefs {
      #[serde(rename = "desktop.main_account")]
      main_account: Option<String>,
   }

   // An id, never a path.
   let id = |id: &String| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
   // The legacy lookup uses the newest file even across installs. For a verified
   // lookup only this install's sessions matching the sole client are evidence.
   let session = [Some(files), roaming.filter(|_| own || only.is_none())]
      .into_iter()
      .flatten()
      .filter_map(|dir| {
         let path = dir.join("session.json");
         let written = fs::metadata(&path).ok()?.modified().ok()?;
         let session = serde_json::from_slice::<Session>(&fs::read(&path).ok()?).ok()?;
         Some((written, session.user_id))
      })
      .filter(|(_, user)| only.is_none_or(|check| id(user) && check(user)))
      .max()
      .map(|(_, user)| user)
      .filter(id);
   let prefs = [Some(files), roaming.filter(|_| own)];
   let mut selections = ["roaming_prefs.json", "device_prefs.json"]
      .into_iter()
      .flat_map(|name| prefs.into_iter().flatten().map(move |dir| dir.join(name)))
      .filter_map(|path| {
         serde_json::from_slice::<Prefs>(&fs::read(path).ok()?)
            .ok()?
            .main_account
            .filter(id)
      });
   let main = selections.next();
   // Both clients can run during a switch. File order alone cannot verify the selection.
   if only.is_some() && selections.any(|other| main.as_ref() != Some(&other)) {
      return None;
   }
   let switched = main
      .clone()
      .filter(|user| user.parse::<u64>().is_ok_and(&runs));
   switched.or(session).or_else(|| main.filter(|id| only.is_none_or(|check| check(id))))
}

/// The JSON in row `key` of Phoenix's `meta` table, like `me` or `selected`.
pub fn meta(database: &Path, key: &str) -> Result<Option<String>, StoreError> {
   let rows = query(
      database,
      "SELECT v FROM meta WHERE k = ?",
      &[key.to_owned()],
   )?;
   Ok(rows.first("v").and_then(Cell::text).map(str::to_owned))
}

/// The signed-in user, the `id` of the store's `me` row. It is read once per
/// account database, since a query from a plugin costs 20 to 30 ms on a phone.
#[must_use]
pub fn current_user(files: &Path) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Me {
      id: serde_json::Value,
   }

   static KNOWN: Mutex<Option<(PathBuf, u64)>> = Mutex::new(None);
   let database = database(files).ok()?;
   let known = KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|(path, _)| *path == database)
      .map(|&(_, id)| id);
   if known.is_some() {
      return known;
   }
   let id = match serde_json::from_str::<Me>(&meta(&database, "me").ok()??).ok()?.id {
      serde_json::Value::String(text) => text.parse().ok()?,
      other => other.as_u64()?,
   };
   *KNOWN.lock().unwrap_or_else(PoisonError::into_inner) = Some((database, id));
   Some(id)
}

/// Channel `?1`'s row: its DM key, its key under each guild Phoenix keeps, then
/// a scan for one under a guild it keeps no row of. `UNION ALL ... LIMIT 1`
/// runs an arm only while those before it found nothing, so a hit never scans.
const CHANNEL: &str = concat!(
   "SELECT k, v FROM channels WHERE k = '00000000000000000000:' || ?1 ",
   "UNION ALL SELECT k, v FROM channels WHERE k IN (SELECT k || ':' || ?1 FROM guilds) ",
   "UNION ALL SELECT k, v FROM channels WHERE k GLOB '*:' || ?1 LIMIT 1",
);

/// Message `?1`, its `k` found on the primary key's covering index first,
/// since a rowid `messages` (Desktop 2.0.101321) would otherwise read every
/// row's JSON.
const MESSAGE: &str =
   "SELECT v FROM messages WHERE k = (SELECT k FROM messages WHERE k GLOB '*:' || ?1 LIMIT 1)";

fn channel_row(database: &Path, channel: u64) -> Option<Rows> {
   let id = format!("{channel:020}");
   query(database, CHANNEL, std::slice::from_ref(&id))
      .or_else(|err| {
         log::warn!("store: channel lookup: {err}");
         query(
            database,
            "SELECT k, v FROM channels WHERE k GLOB '*:' || ? LIMIT 1",
            &[id],
         )
      })
      .ok()
}

/// The guild `channel` is in within `database`, from the `<guild>:<channel>`
/// key Phoenix keeps it under, where DMs have guild 0.
#[must_use]
pub fn channel_guild_in(database: &Path, channel: u64) -> Option<u64> {
   let rows = channel_row(database, channel)?;
   let guild = rows.first("k")?.text()?.split_once(':')?.0.parse().ok()?;
   (guild != 0).then_some(guild)
}

/// The guild `channel` is in, from the `<guild>:<channel>` key Phoenix keeps
/// it under, where DMs have guild 0.
#[must_use]
pub fn channel_guild(files: &Path, channel: u64) -> Option<u64> {
   channel_guild_in(&database(files).ok()?, channel)
}

/// `channel`'s type as Discord numbers it, from the channel Phoenix keeps.
#[must_use]
pub fn channel_type(files: &Path, channel: u64) -> Option<u16> {
   #[derive(serde::Deserialize)]
   struct Channel {
      #[serde(rename = "type")]
      kind: u16,
   }
   let rows = channel_row(&database(files).ok()?, channel)?;
   serde_json::from_str::<Channel>(rows.first("v")?.text()?)
      .ok()
      .map(|channel| channel.kind)
}

/// Message `id`, from the `<channel>:<message>` key Phoenix keeps it under.
#[must_use]
pub fn message(files: &Path, id: u64) -> Option<serde_json::Value> {
   let rows = query(&database(files).ok()?, MESSAGE, &[format!("{id:020}")]).ok()?;
   serde_json::from_str(rows.first("v")?.text()?).ok()
}

/// Runs `sql` with `args` bound to its `?`s.
pub fn query(database: &Path, sql: &str, args: &[String]) -> Result<Rows, StoreError> {
   crate::platform()
      .ok_or(StoreError::NotStarted)?
      .query(database, sql, args)
}

/// Runs a single statement against a read-only view of Phoenix's cache.
#[cfg(feature = "sqlite")]
pub fn sqlite(database: &Path, sql: &str, args: &[String]) -> Result<Rows, StoreError> {
   let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
   #[cfg(unix)]
   return snapshot::query(database, flags, |conn| execute(conn, sql, args));
   #[cfg(not(unix))]
   {
      let conn = Connection::open_with_flags(database, flags)?;
      let _ = conn.busy_timeout(std::time::Duration::from_secs(3));
      execute(&conn, sql, args)
   }
}

#[cfg(feature = "sqlite")]
fn execute(conn: &Connection, sql: &str, args: &[String]) -> Result<Rows, StoreError> {
   let mut stmt = conn.prepare(sql)?;
   let columns = stmt.column_names().map(str::to_owned).collect::<Vec<_>>();
   let col_count = columns.len();

   let mut cursor = stmt.query(params_from_iter(args.iter().map(String::as_str)))?;
   let mut rows = Vec::new();
   while rows.len() < ROW_LIMIT
      && let Some(row) = cursor.next()?
   {
      let mut cells = Vec::with_capacity(col_count);
      for index in 0..col_count {
         let cell = match row.get_ref(index)? {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(value) => Cell::Integer(value),
            ValueRef::Real(value) => Cell::Float(value),
            ValueRef::Text(bytes) => Cell::Text(String::from_utf8_lossy(bytes).into_owned()),
            ValueRef::Blob(bytes) => Cell::Blob(bytes.to_vec()),
         };
         cells.push(cell);
      }
      rows.push(cells);
   }
   Ok(Rows { columns, rows })
}

#[cfg(feature = "sqlite")]
impl From<rusqlite::Error> for StoreError {
   fn from(err: rusqlite::Error) -> Self {
      Self::Sql {
         message: err.to_string(),
      }
   }
}

#[cfg(test)]
mod tests {
   use std::time::{
      Duration,
      SystemTime,
   };

   use super::*;

   #[test]
   fn caches_skip_files_beside_the_account_directories() {
      let files = std::env::temp_dir().join(format!("phoenix-caches-{}", std::process::id()));
      let _ = fs::remove_dir_all(&files);
      let account = files.join("store").join("1");
      fs::create_dir_all(&account).unwrap();
      fs::write(account.join("cache.sqlite"), b"").unwrap();
      fs::write(files.join("store").join("notes.txt"), b"").unwrap();
      fs::create_dir_all(files.join("store").join("2")).unwrap();
      assert_eq!(caches(&files).unwrap(), [account.join("cache.sqlite")]);
      let _ = fs::remove_dir_all(&files);
   }

   #[test]
   fn database_prefers_the_account_in_front() {
      let files = std::env::temp_dir().join(format!("phoenix-store-{}", std::process::id()));
      let _ = fs::remove_dir_all(&files);
      let cache = |id: &str, age: u64| {
         let dir = files.join("store").join(id);
         fs::create_dir_all(&dir).unwrap();
         let file = fs::File::create(dir.join("cache.sqlite")).unwrap();
         file
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
         dir.join("cache.sqlite")
      };
      // Only `files`, so a real Discord's roaming folder never counts.
      let database = |runs: &dyn Fn(u64) -> bool| {
         cache_of(
            &files,
            front_in(&files, None, false, runs, None).as_deref(),
         )
         .unwrap()
      };
      let nothing_runs = |_| false;
      let front = cache("1", 60);
      let newest = cache("2", 0);
      let switched = cache("3", 120);
      assert_eq!(database(&nothing_runs), newest);
      let prefs = |name: &str, main: &str| {
         fs::write(
            files.join(name),
            format!(r#"{{"desktop.main_account":"{main}","other":1}}"#),
         )
         .unwrap();
      };
      prefs("device_prefs.json", "1");
      assert_eq!(database(&nothing_runs), front);
      for unusable in ["4", "../2", ""] {
         prefs("device_prefs.json", unusable);
         assert_eq!(database(&nothing_runs), newest);
      }
      prefs("device_prefs.json", "3");
      fs::write(
         files.join("session.json"),
         r#"{"user_id":"1","server_time_ms":1}"#,
      )
      .unwrap();
      assert_eq!(database(&nothing_runs), front);
      let verified =
         |only: &dyn Fn(&str) -> bool| front_in(&files, None, false, |user| user == 3, Some(only));
      assert_eq!(verified(&|_| false).as_deref(), Some("3"));
      // The switcher moves `desktop.main_account` and leaves `session.json`.
      assert_eq!(database(&|user| user == 3), switched);
      prefs("roaming_prefs.json", "../3");
      assert_eq!(database(&|user| user == 3), switched);
      prefs("roaming_prefs.json", "2");
      assert_eq!(database(&|user| user == 3), front);
      assert_eq!(database(&|user| user == 2), newest);
      let both = || front_in(&files, None, false, |_| true, Some(&|_| false));
      assert_eq!(both(), None);
      prefs("device_prefs.json", "2");
      assert_eq!(both().as_deref(), Some("2"));
      assert_eq!(verified(&|_| false), None);
      assert_eq!(verified(&|user| user == "1").as_deref(), Some("1"));
      let roaming = files.join("roaming");
      fs::create_dir(&roaming).unwrap();
      fs::write(roaming.join("session.json"), r#"{"user_id":"4"}"#).unwrap();
      fs::File::options()
         .write(true)
         .open(files.join("session.json"))
         .unwrap()
         .set_modified(SystemTime::now() - Duration::from_secs(60))
         .unwrap();
      let session = |own, only: Option<&dyn Fn(&str) -> bool>| {
         front_in(&files, Some(&roaming), own, |_| false, only)
      };
      assert_eq!(session(false, None).as_deref(), Some("4"));
      for own in [false, true] {
         assert_eq!(session(own, Some(&|id| id == "1")).as_deref(), Some("1"));
      }
      assert_eq!(session(false, Some(&|id| id == "4")), None);
      fs::remove_dir_all(&files).unwrap();
   }

   #[cfg(feature = "sqlite")]
   #[test]
   fn sqlite_channel_and_message_lookups() {
      let dir = std::env::temp_dir().join(format!("phoenix-store-lookup-{}", std::process::id()));
      fs::create_dir_all(&dir).unwrap();
      let db = dir.join("cache.sqlite");
      Connection::open(&db)
         .unwrap()
         .execute_batch(
            "CREATE TABLE guilds (k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE channels (k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE messages (k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL);
             INSERT INTO guilds VALUES ('00000000000000000007', '');
             INSERT INTO channels VALUES
                ('00000000000000000000:00000000000000000011', 'dm'),
                ('00000000000000000007:00000000000000000042', 'guild'),
                ('00000000000000000009:00000000000000000043', 'no guild row');
             INSERT INTO messages
                VALUES ('00000000000000000042:00000000000000000100', 'message');",
         )
         .unwrap();
      let v = |sql: &str, id: u64| {
         let rows = sqlite(&db, sql, &[format!("{id:020}")]).unwrap();
         rows.first("v").and_then(Cell::text).map(str::to_owned)
      };
      assert_eq!(v(CHANNEL, 11).as_deref(), Some("dm"));
      assert_eq!(v(CHANNEL, 42).as_deref(), Some("guild"));
      assert_eq!(v(CHANNEL, 43).as_deref(), Some("no guild row"));
      assert_eq!(v(CHANNEL, 44), None);
      assert_eq!(v(MESSAGE, 100).as_deref(), Some("message"));
      assert_eq!(v(MESSAGE, 42), None);
      let plan = sqlite(&db, &format!("EXPLAIN QUERY PLAN {MESSAGE}"), &[
         String::new(),
      ])
      .unwrap();
      assert!(
         plan
            .rows
            .iter()
            .flatten()
            .filter_map(Cell::text)
            .any(|row| row.contains("COVERING INDEX"))
      );
      fs::remove_dir_all(&dir).unwrap();
   }
}
