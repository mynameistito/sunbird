type Avatar = {
  guildAvatar?: string | null;
  avatar?: string | null;
  discriminator?: string | null;
};

type Voice = {
  guild_id?: string;
  user_id: string;
  channel_id: string | null;
  member?: { avatar?: string | null; user?: Pick<Avatar, 'avatar' | 'discriminator'> };
};

type Guild = { id?: string; guild_id?: string; voice_states?: Voice[] };
type Passive = { guild_id: string; updated_voice_states?: Voice[]; removed_voice_states?: string[] };

const speaker = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 9v6h4l5 5V4L7 9H3zm11-1v8a4.5 4.5 0 0 0 0-8zm0-5v2a7.3 7.3 0 0 1 0 14v2a9.3 9.3 0 0 0 0-18z"/></svg>';
const person = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 2a5 5 0 1 0 0 10 5 5 0 1 0 0-10zM3 22a9 8 0 0 1 18 0z"/></svg>';
const limit = 3;
const guilds = new Map<string, Map<string, Avatar>>();
const previews = new Map<string, { row?: Phoenix.Rendered[] }>();

// The settings row gates the entire result, including users missing from the local cache.
const query = `
  SELECT json_extract(CAST(m.v AS TEXT), '$.avatar') AS guildAvatar,
         json_extract(CAST(u.v AS TEXT), '$.avatar') AS avatar,
         json_extract(CAST(u.v AS TEXT), '$.discriminator') AS discriminator
  FROM user_guild_settings s
  CROSS JOIN json_each(?) ids
  LEFT JOIN members m ON m.k = s.k || ':' || ids.value
  LEFT JOIN users u ON u.k = ids.value
  WHERE s.k = ?
    AND json_extract(CAST(s.v AS TEXT), '$.muted') = 1
    AND (json_extract(CAST(s.v AS TEXT), '$.mute_config.end_time') IS NULL
         OR julianday(json_extract(CAST(s.v AS TEXT), '$.mute_config.end_time')) > julianday('now'))
  ORDER BY ids.key`;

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

function invalidate(guild: string) {
  if (previews.delete(guild)) tooltip?.update?.(guild);
}

function reset() {
  guilds.clear();
  previews.clear();
  tooltip?.update?.();
}

function voice(state: Voice, guild = state.guild_id) {
  const user = state.user_id;
  if (!guild || !/^\d+$/.test(guild) || !/^\d+$/.test(user)) return;
  let roster = guilds.get(guild);
  if (state.channel_id === null) {
    if (roster?.delete(user)) invalidate(guild);
    return;
  }
  if (!state.channel_id) return;
  if (!roster) guilds.set(guild, roster = new Map());
  const old = roster.get(user);
  const member = state.member;
  const profile = {
    guildAvatar: member?.avatar === undefined ? old?.guildAvatar : member.avatar,
    avatar: member?.user?.avatar === undefined ? old?.avatar : member.user.avatar,
    discriminator: member?.user?.discriminator ?? old?.discriminator,
  };
  if (old && old.guildAvatar === profile.guildAvatar && old.avatar === profile.avatar &&
      old.discriminator === profile.discriminator) return;
  roster.set(user, profile);
  invalidate(guild);
}

function snapshot(data: Guild) {
  const guild = data.id ?? data.guild_id;
  if (!guild || !Array.isArray(data.voice_states)) return;
  guilds.delete(guild);
  invalidate(guild);
  for (const state of data.voice_states) voice(state, guild);
}

async function load(guild: string, roster: Map<string, Avatar>, preview: { row?: Phoenix.Rendered[] }) {
  const users = Array.from(roster.keys()).slice(0, limit);
  const keys = users.map(id => id.padStart(20, '0'));
  const rows = await phoenix.stores.sql<Avatar>(query, JSON.stringify(keys), guild.padStart(20, '0')).catch(() => []);
  // A join, leave or account switch can supersede this read.
  if (previews.get(guild) !== preview) return;
  if (rows.length === users.length) {
    const icons = users.map((id, i) => {
      const live = roster.get(id);
      const cached = rows[i];
      const uri = avatarUrl(guild, id, {
        guildAvatar: live?.guildAvatar === undefined ? cached.guildAvatar : live.guildAvatar,
        avatar: live?.avatar === undefined ? cached.avatar : live.avatar,
        discriminator: live?.discriminator ?? cached.discriminator,
      });
      return { svg: person, uri, radius: 16 };
    });
    preview.row = [{ icons: [{ svg: speaker }] }, { icons }];
    if (roster.size > limit) preview.row.push(`+${roster.size - limit}`);
    tooltip?.update?.(guild);
  }
  // Timed mutes can expire without a settings event.
  await phoenix.sleep(30_000);
  if (previews.get(guild) === preview) invalidate(guild);
}

function render({ guildId }: { guildId: string }): Phoenix.Rendered[] | undefined {
  const cached = previews.get(guildId);
  if (cached) return cached.row;
  const preview = {};
  previews.set(guildId, preview);
  const roster = guilds.get(guildId);
  if (roster?.size) void load(guildId, roster, preview);
}

const tooltip = phoenix.ui.addServerTooltip?.({ render });

function listen<T>(event: Phoenix.Sig<unknown> | undefined, handler: (payload: T) => void) {
  if (event) phoenix.on(event, payload => handler(payload as T));
}

const gateway = phoenix.gateway;
listen<Voice>(gateway.voiceStateUpdate, state => voice(state));
listen<Voice[] | Guild>(gateway.voiceStateUpdateBatch, batch => {
  const guild = Array.isArray(batch) ? undefined : batch.guild_id;
  for (const state of Array.isArray(batch) ? batch : batch.voice_states ?? []) voice(state, guild);
});
listen<Passive>(gateway.passiveUpdateV2, data => {
  for (const state of data.updated_voice_states ?? []) voice(state, data.guild_id);
  for (const id of data.removed_voice_states ?? []) {
    if (guilds.get(data.guild_id)?.delete(id)) invalidate(data.guild_id);
  }
});
listen<{ guilds: Guild[] }>(gateway.readySupplemental, data => {
  reset();
  for (const guild of data.guilds ?? []) snapshot(guild);
});
listen(gateway.guildCreate, snapshot);
listen<{ id: string }>(gateway.guildDelete, ({ id }) => {
  guilds.delete(id);
  invalidate(id);
});
listen<{ guild_id: string }>(gateway.userGuildSettingsUpdate, data => invalidate(data.guild_id));
phoenix.onAccountSwitch(reset);
