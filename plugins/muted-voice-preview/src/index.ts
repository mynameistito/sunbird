type Avatar = {
  guildAvatar?: string | null;
  avatar?: string | null;
  discriminator?: string | null;
};

type Participant = Avatar & { channel: string };
type Preview = { row?: Phoenix.Rendered[]; refreshAt?: number; pending?: boolean };
type CachedAvatar = Avatar & { userId: string; total: number; muteEnd: number | null };

const speaker = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 9v6h4l5 5V4L7 9H3zm11-1v8a4.5 4.5 0 0 0 0-8zm0-5v2a7.3 7.3 0 0 1 0 14v2a9.3 9.3 0 0 0 0-18z"/></svg>';
const person = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2a5 5 0 1 0 0 10 5 5 0 1 0 0-10zM3 22a9 8 0 0 1 18 0z"/></svg>';
const limit = 3;
const guilds = new Map<string, Map<string, Participant>>();
const previews = new Map<string, Preview>();
let currentUser: string | undefined;

// Phoenix stores effective permissions first in channel_access. Check VIEW_CHANNEL
// before counting or limiting, even when the participant has no cached profile.
const query = `
  SELECT ltrim(ids.key, '0') AS userId, count(*) OVER () AS total,
         json_extract(CAST(m.v AS TEXT), '$.avatar') AS guildAvatar,
         json_extract(CAST(u.v AS TEXT), '$.avatar') AS avatar,
         json_extract(CAST(u.v AS TEXT), '$.discriminator') AS discriminator,
         unixepoch(json_extract(CAST(s.v AS TEXT), '$.mute_config.end_time'), 'subsec') * 1000 AS muteEnd
  FROM user_guild_settings s
  CROSS JOIN json_each(?) ids
  JOIN channel_access a ON a.k = s.k || ':' || ids.value
  LEFT JOIN members m ON m.k = s.k || ':' || ids.key
  LEFT JOIN users u ON u.k = ids.key
  WHERE s.k = ?
    AND json_type(CAST(a.v AS TEXT), '$[0]') = 'integer'
    AND (json_extract(CAST(a.v AS TEXT), '$[0]') & 1024) != 0
    AND json_extract(CAST(s.v AS TEXT), '$.muted') = 1
    AND (json_extract(CAST(s.v AS TEXT), '$.mute_config.end_time') IS NULL
         OR julianday(json_extract(CAST(s.v AS TEXT), '$.mute_config.end_time')) > julianday('now'))
  ORDER BY ids.id LIMIT ${limit}`;

function avatarUrl(guild: string, user: string, profile: Avatar): string {
  const cdn = 'https://cdn.discordapp.com';
  const hash = /^(?:a_)?[a-f0-9]{32}$/i;
  if (profile.guildAvatar && hash.test(profile.guildAvatar)) {
    return `${cdn}/guilds/${guild}/users/${user}/avatars/${profile.guildAvatar}.webp?size=64`;
  }
  if (profile.avatar && hash.test(profile.avatar)) {
    return `${cdn}/avatars/${user}/${profile.avatar}.webp?size=64`;
  }
  const legacy = Number(profile.discriminator);
  const index = Number.isInteger(legacy) && legacy > 0 ? legacy % 5 : Number((BigInt(user) >> 22n) % 6n);
  return `${cdn}/embed/avatars/${index}.png`;
}

function invalidate(guild: string, accessChanged = false) {
  const previous = previews.get(guild);
  if (!previous || (previous.pending && !accessChanged)) return;
  // Clear the host's cached row even for inactive tooltips. update renders synchronously.
  const pending = { pending: true };
  previews.set(guild, pending);
  if (previous.row) tooltip?.update?.(guild);
  // Let Phoenix apply permission changes to its cache before reading it again.
  void (accessChanged ? phoenix.sleep(500) : Promise.resolve()).then(() => {
    if (previews.get(guild) !== pending) return;
    previews.delete(guild);
    if (tooltip?.isLatest?.(guild) !== false) tooltip?.update?.(guild);
  });
}

function reset() {
  guilds.clear();
  previews.clear();
  tooltip?.update?.();
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function id(value: unknown): value is string {
  return typeof value === 'string' && /^[1-9]\d{0,19}$/.test(value);
}

function field(value: unknown, previous?: string | null) {
  return value === null || typeof value === 'string' ? value : previous;
}

function leave(guild: string, user: string) {
  if (guilds.get(guild)?.delete(user)) invalidate(guild);
}

function voice(state: unknown, parent?: string) {
  if (!record(state)) return;
  const guild = state.guild_id ?? parent;
  const user = state.user_id;
  if (!id(guild) || !id(user) || (parent && guild !== parent)) return;
  if (state.channel_id === null) return leave(guild, user);
  if (!id(state.channel_id)) return;
  let roster = guilds.get(guild);
  if (!roster) {
    roster = new Map();
    guilds.set(guild, roster);
  }
  const old = roster.get(user);
  const member = record(state.member) ? state.member : undefined;
  const account = record(member?.user) ? member.user : undefined;
  const profile = {
    channel: state.channel_id,
    guildAvatar: field(member?.avatar, old?.guildAvatar),
    avatar: field(account?.avatar, old?.avatar),
    discriminator: field(account?.discriminator, old?.discriminator),
  };
  if (old?.channel === profile.channel && old.guildAvatar === profile.guildAvatar && old.avatar === profile.avatar &&
      old.discriminator === profile.discriminator) return;
  roster.set(user, profile);
  invalidate(guild);
}

function snapshot(data: unknown) {
  if (!record(data) || !Array.isArray(data.voice_states)) return;
  const guild = data.id ?? data.guild_id;
  if (!id(guild)) return;
  guilds.delete(guild);
  invalidate(guild);
  for (const state of data.voice_states) voice(state, guild);
}

async function load(guild: string, roster: Map<string, Participant>, preview: Preview, retry = true): Promise<void> {
  const keys = Object.fromEntries(Array.from(roster, ([user, { channel }]) =>
    [user.padStart(20, '0'), channel.padStart(20, '0')]));
  let rows: CachedAvatar[];
  try {
    rows = await phoenix.stores.sql<CachedAvatar>(query, JSON.stringify(keys), guild.padStart(20, '0'));
  } catch (error) {
    phoenix.log.warn('Unable to read muted voice preview from the local cache', error);
    // The host caches the empty row even on a second hover of the same server.
    // Retry once in place so a successful read updates that row without another hover.
    if (previews.get(guild) !== preview) return;
    if (retry) {
      await phoenix.sleep(1_000);
      if (previews.get(guild) !== preview) return;
      if (tooltip?.isLatest?.(guild) !== false) return load(guild, roster, preview, false);
    }
    preview.refreshAt = retry ? 0 : Date.now() + 30_000;
    return;
  }
  // A join, leave or account switch can supersede this read.
  if (previews.get(guild) !== preview) return;
  preview.refreshAt = Date.now() + 30_000;
  if (rows.length) {
    const icons = rows.map(cached => {
      const id = cached.userId;
      const live = roster.get(id);
      const uri = avatarUrl(guild, id, {
        guildAvatar: live?.guildAvatar === undefined ? cached.guildAvatar : live.guildAvatar,
        avatar: live?.avatar === undefined ? cached.avatar : live.avatar,
        discriminator: live?.discriminator ?? cached.discriminator,
      });
      return { svg: person, uri, radius: 16 };
    });
    preview.row = [{ icons: [{ svg: speaker }] }, { icons }];
    if (rows[0].total > limit) preview.row.push(`+${rows[0].total - limit}`);
    tooltip?.update?.(guild);
  }
  // A timed mute can end without a settings event. Clear the existing row without another read.
  const end = rows[0]?.muteEnd;
  if (!end) return;
  while (end > Date.now()) {
    await phoenix.sleep(Math.min(end - Date.now(), 3_600_000));
    if (previews.get(guild) !== preview) return;
  }
  preview.row = undefined;
  preview.refreshAt = Date.now() + 30_000;
  tooltip?.update?.(guild);
}

function render({ guildId }: { guildId: string }): Phoenix.Rendered[] | undefined {
  const cached = previews.get(guildId);
  if (cached && (cached.refreshAt === undefined || Date.now() < cached.refreshAt)) return cached.row;
  const preview = {};
  previews.set(guildId, preview);
  const roster = guilds.get(guildId);
  if (roster?.size) void load(guildId, roster, preview);
}

const tooltip = phoenix.ui.addServerTooltip?.({ render });

function listen(event: Phoenix.Sig<unknown> | undefined, handler: (payload: unknown) => void) {
  if (event) phoenix.on(event, handler);
}

const gateway = phoenix.gateway;
listen(gateway.ready, data => {
  currentUser = record(data) && record(data.user) && id(data.user.id) ? data.user.id : undefined;
});
listen(gateway.voiceStateUpdate, state => voice(state));
listen(gateway.voiceStateUpdateBatch, batch => {
  if (Array.isArray(batch)) {
    for (const state of batch) voice(state);
  } else if (record(batch) && Array.isArray(batch.voice_states)) {
    const guild = id(batch.guild_id) ? batch.guild_id : undefined;
    for (const state of batch.voice_states) voice(state, guild);
  }
});
listen(gateway.passiveUpdateV2, data => {
  if (!record(data) || !id(data.guild_id)) return;
  if (Array.isArray(data.updated_voice_states)) {
    for (const state of data.updated_voice_states) voice(state, data.guild_id);
  }
  if (Array.isArray(data.removed_voice_states)) {
    for (const user of data.removed_voice_states) {
      if (id(user)) leave(data.guild_id, user);
    }
  }
});
listen(gateway.readySupplemental, data => {
  if (!record(data) || !Array.isArray(data.guilds)) return;
  reset();
  for (const guild of data.guilds) snapshot(guild);
});
listen(gateway.guildCreate, snapshot);
for (const event of [gateway.channelUpdate, gateway.channelDelete, gateway.guildRoleCreate,
  gateway.guildRoleUpdate, gateway.guildRoleDelete, gateway.guildMemberUpdate, gateway.guildUpdate]) {
  listen(event, data => {
    if (!record(data)) return;
    if (event === gateway.guildMemberUpdate && currentUser && record(data.user) &&
        id(data.user.id) && data.user.id !== currentUser) return;
    const guild = data.guild_id ?? data.id;
    if (id(guild)) invalidate(guild, true);
  });
}
listen(gateway.guildDelete, data => {
  if (!record(data) || !id(data.id)) return;
  guilds.delete(data.id);
  invalidate(data.id);
});
listen(gateway.userGuildSettingsUpdate, data => {
  if (record(data) && id(data.guild_id)) invalidate(data.guild_id);
});
phoenix.onAccountSwitch(user => {
  currentUser = user;
  reset();
});
