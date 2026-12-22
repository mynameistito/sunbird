use phoenix_runtime::{Decoration, Rendered};
use plugin_harness::{
   App,
   Change,
   Event,
   Host,
   scenario,
};

const SPEAKER: &str = "\u{1F50A}";
const STRUCK: &str = "\u{1F507}";

fn member(app: &App, user: u64, fallback: &str) -> String {
   if matches!(app.host(), Host::Android | Host::Ios) {
      fallback.to_owned()
   } else {
      format!("{fallback}\nIn Voice Chat\nPrivate call\nuser{user}")
   }
}

fn beside(app: &App, spot: Decoration, user: u64) -> Vec<String> {
   app.decorations(spot, user)
      .iter()
      .map(Rendered::text)
      .collect()
}

scenario!(marks_someone_while_they_are_in_voice, |app| {
   let user = app.user().id();

   app.change(Change::Voice {
      user,
      channel: Some(500),
   });
   assert_eq!(beside(app, Decoration::MemberName, user), [member(
      app, user, SPEAKER
   )]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
   if !matches!(app.host(), Host::Android | Host::Ios) {
      let header = app.decorations(Decoration::AuthorName, user);
      let preview = header[0].voice.as_ref().unwrap();
      assert_eq!(preview.channel, 500);
      assert_eq!(preview.label, "Private call");
      assert!(header[0].pieces[0].icons[0].frames[0].contains("-5 -5 34 34"));
   }

   app.change(Change::Voice {
      user,
      channel: None,
   });
   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
});

scenario!(strikes_the_speaker_for_a_muted_microphone, |app| {
   let user = app.user().id();

   app.change(Change::VoiceMuted { user, channel: 500 });

   assert_eq!(beside(app, Decoration::MemberName, user), [member(
      app, user, STRUCK
   )]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [STRUCK]);
});

scenario!(draws_only_where_it_is_switched_on, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("memberList").switch(false);

   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
});

scenario!(draws_only_in_the_member_list_with_headers_off, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("messageHeaders").switch(false);

   assert_eq!(beside(app, Decoration::MemberName, user), [member(
      app, user, SPEAKER
   )]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [""; 0]);
});

scenario!(draws_again_once_switched_back_on, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("memberList").switch(false);
   app.setting("memberList").switch(true);

   assert_eq!(beside(app, Decoration::MemberName, user), [member(
      app, user, SPEAKER
   )]);
});

scenario!(keeps_a_place_switched_off_after_a_restart, |app| {
   let user = app.user().id();
   app.setting("memberList").switch(false);

   app.restart();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
});

scenario!(forgets_server_voice_on_a_reconnect_but_not_calls, |app| {
   let guild = app.server();
   let channel = guild.channel().id();
   let server = guild.id();
   let (in_server, in_call) = (app.user().id(), app.user().id());
   app.change(Change::Streaming {
      user: in_server,
      server: Some(server),
      channel,
   });
   app.change(Change::Streaming {
      user:    in_call,
      server:  None,
      channel: 501,
   });

   if !matches!(app.host(), Host::Android | Host::Ios) {
      let drawn = app.decorations(Decoration::MemberName, in_server);
      let card = drawn[0].voice.as_ref().unwrap();
      assert_eq!(card.guild, Some(server));
      assert_eq!(card.channel, channel);
      assert_eq!(card.label, format!("channel-{channel}"));
      let headers = app.decorations(Decoration::AuthorName, in_server);
      assert_eq!(headers[0].voice.as_ref().unwrap().label, card.label);
      assert_eq!(card.participants, [(in_server, None)]);
   }
   app.change(Change::Presences);

   assert_eq!(beside(app, Decoration::MemberName, in_server), [""; 0]);
   assert_eq!(beside(app, Decoration::MemberName, in_call), [member(
      app, in_call, SPEAKER
   )]);
});

scenario!(refreshes_other_channels_when_the_server_is_renamed, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let guild = app.server();
   let user = app.user().id();
   guild.rename("Old");
   app.change(Change::Streaming {
      user,
      server: Some(guild.id()),
      channel: 500,
   });
   let before = app.redraws(Decoration::MemberName, user);
   let headers = app.redraws(Decoration::AuthorName, user);
   guild.rename("New");
   app.change(Change::Streaming {
      user:    app.user().id(),
      server:  Some(guild.id()),
      channel: 501,
   });
   assert!(app.redraws(Decoration::MemberName, user) > before);
   assert!(app.redraws(Decoration::AuthorName, user) > headers);
   let drawn = app.decorations(Decoration::MemberName, user);
   assert_eq!(
      drawn[0].voice.as_ref().unwrap().label,
      "New  ›  Voice channel"
   );
});

scenario!(rejects_a_switch_during_preview_publication, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });
   assert_eq!(app.decorations(Decoration::MemberName, user)[0].voice.as_ref().unwrap().account, 1);
   for spot in [Decoration::MemberName, Decoration::AuthorName] {
      app.accounts(1, false);
      app.switch_after_front_read(42);
      // A rejection during publication leaves only the original glyph.
      let drawn = phoenix_runtime::wasm_decorate(spot, user);
      assert_eq!(drawn.len(), 1);
      assert_eq!(drawn[0].text(), SPEAKER);
      assert_eq!(drawn[0].pieces[0].icons.len(), 1);
      assert!(drawn[0].voice.is_none());
   }
   let before = app.redraws(Decoration::MemberName, user);
   app.accounts(1, false);
   app.wait_until("recheck refused preview", |app| app.redraws(Decoration::MemberName, user) > before);
   assert_eq!(app.decorations(Decoration::MemberName, user)[0].voice.as_ref().unwrap().account, 1);
   app.accounts(42, true);
   // Once the switch is visible at render entry even the old icon is gone.
   assert_eq!(app.decorations(Decoration::MemberName, user), [] as [Rendered; 0]);
});

scenario!(unattributed_reconnect_preserves_foreground_calls, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let member = app.user().id();
   let friend = app.user().id();
   app.change(Change::Streaming {
      user: member,
      server: Some(123),
      channel: 500,
   });
   app.change(Change::Voice {
      user: friend,
      channel: Some(501),
   });
   app.accounts(1, true);
   let event = phoenix_runtime::gateway::event("READY_SUPPLEMENTAL").unwrap();
   phoenix_runtime::gateway::observe(event, r#"{"guilds":[]}"#);
   assert_eq!(beside(app, Decoration::AuthorName, member), [SPEAKER]);
   assert_eq!(beside(app, Decoration::AuthorName, friend), [SPEAKER]);
});

scenario!(ignores_background_voice_and_delayed_switches, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let user = app.user().id();
   app.accounts(1, true);
   app.change(Change::Voice {
      user,
      channel: Some(499),
   });
   assert_eq!(app.decorations(Decoration::MemberName, user), [] as [Rendered; 0]);
   app.gateway_json(Event::Ready, r#"{"user":{"id":"1"}}"#);
   app.other_gateway_json(Event::Ready, r#"{"user":{"id":"42"}}"#);
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });
   app.other_gateway_json(Event::VoiceStateUpdate, &format!(
      r#"{{"user_id":"{user}","channel_id":"999"}}"#
   ));
   let channel = || app.decorations(Decoration::MemberName, user)[0].voice.as_ref().unwrap().channel;
   assert_eq!(channel(), 500);
   phoenix_runtime::wasm::host().unwrap().account_switched(42);
   assert_eq!(channel(), 500);
   app.accounts(42, true);
   let host = phoenix_runtime::wasm::host().unwrap();
   host.account_switched(42);
   assert_eq!(channel(), 999);
   app.accounts(1, true);
   host.account_switched(1);
   assert_eq!(channel(), 500);
   app.other_gateway_json(Event::VoiceStateUpdate, &format!(
      r#"{{"user_id":"{user}","channel_id":null}}"#
   ));
   app.accounts(42, true);
   host.account_switched(42);
   assert_eq!(app.decorations(Decoration::MemberName, user), [] as [Rendered; 0]);
});

scenario!(drops_old_calls_before_drawing_after_an_account_switch, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let user = app.user().id();
   let other = app.user().id();
   for member in [user, other] {
      app.change(Change::Voice {
         user: member,
         channel: Some(500),
      });
   }
   let before = app.decorations(Decoration::MemberName, user);
   assert_eq!(before[0].voice.as_ref().unwrap().total, 2);

   app.accounts(777, true);
   for spot in [Decoration::MemberName, Decoration::AuthorName] {
      assert_eq!(app.decorations(spot, user), [] as [Rendered; 0]);
   }

   app.gateway_json(Event::Ready, r#"{"user":{"id":"777"}}"#);
   // The first event for the new account must survive the reset, without
   // bringing along anyone else from the previous account's call.
   app.change(Change::Voice {
      user,
      channel: Some(501),
   });
   let after = app.decorations(Decoration::MemberName, user);
   let card = after[0].voice.as_ref().unwrap();
   assert_eq!((card.channel, card.total), (501, 1));
   assert_eq!(app.decorations(Decoration::AuthorName, other), [] as [Rendered; 0]);
});

scenario!(does_not_enrich_from_another_accounts_cache, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let previous = app.user().id();
   app.change(Change::Voice {
      user: previous,
      channel: Some(500),
   });
   let user = app.user();
   user.display_name("Other account");
   app.accounts(777, true);
   app.gateway_json(Event::Ready, r#"{"user":{"id":"777"}}"#);
   app.change(Change::Voice {
      user: user.id(),
      channel: Some(500),
   });
   assert_eq!(app.decorations(Decoration::MemberName, previous), [] as [Rendered; 0]);
   let drawn = app.decorations(Decoration::MemberName, user.id());
   assert_eq!(drawn[0].text(), format!("{SPEAKER}\nIn Voice Chat\nPrivate call\n1 participant"));
   assert_eq!(drawn[0].voice.as_ref().unwrap().participants, [(user.id(), None)]);
});

scenario!(retries_a_successful_lookup_when_a_user_row_arrives_late, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let next = app.user().id() + 1;
   let before = app.query_count();
   app.change(Change::Voice {
      user: next,
      channel: Some(500),
   });
   assert_eq!(app.query_count(), before + 1);
   let late = app.user();
   assert_eq!(late.id(), next);
   late.display_name("Alex");
   // The first timer sees another account without a confirmed switch.
   // The original account is back by the next tick, with no new event.
   app.accounts(42, true);
   app.switch_after_front_read(1);
   std::thread::sleep(std::time::Duration::from_secs(6));
   assert_eq!(app.query_count(), before + 1);
   app.wait_until("automatic retry for a late user row", |app| app.query_count() >= before + 2);
   assert_eq!(beside(app, Decoration::MemberName, next), [
      "\u{1F50A}\nIn Voice Chat\nPrivate call\nAlex"
   ]);
});

scenario!(retries_a_busy_cache_without_another_voice_event, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let user = app.user();
   user.display_name("Alex");
   // Observe the fifth query without drawing a row or sending another event.
   let before = app.query_count();
   for _ in 0..4 {
      app.fail_next_query();
   }
   app.change(Change::Voice {
      user:    user.id(),
      channel: Some(500),
   });
   app.wait_until("scheduled participant lookup", |app| app.query_count() >= before + 5);
   assert_eq!(beside(app, Decoration::MemberName, user.id()), [
      "\u{1F50A}\nIn Voice Chat\nPrivate call\nAlex"
   ]);
});

scenario!(shows_eight_portraits_before_counting_overflow, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let users = std::array::from_fn::<_, 9, _>(|_| app.user().id());
   for user in users {
      app.change(Change::Voice {
         user,
         channel: Some(500),
      });
   }
   let drawn = app.decorations(Decoration::MemberName, users[0]);
   let card = drawn[0].voice.as_ref().unwrap();
   assert_eq!(card.participants.len(), 8);
   assert_eq!(card.total, 9);
});

scenario!(updates_the_roster_when_someone_moves, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let a = app.user();
   let b = app.user();
   a.display_name("Alex");
   b.display_name("Sam");
   for user in [a.id(), b.id()] {
      app.change(Change::Voice {
         user,
         channel: Some(500),
      });
   }
   assert_eq!(beside(app, Decoration::MemberName, a.id()), [
      "\u{1F50A}\nIn Voice Chat\nPrivate call\nAlex, Sam"
   ]);
   let drawn = app.decorations(Decoration::MemberName, a.id());
   let card = drawn[0].voice.as_ref().unwrap();
   assert_eq!(card.guild, None);
   assert_eq!(card.total, 2);
   assert_eq!(card.participants, [(a.id(), None), (b.id(), None)]);
   let before_a = app.redraws(Decoration::MemberName, a.id());
   let before_b = app.redraws(Decoration::MemberName, b.id());
   b.display_name("Robin");
   app.change(Change::Voice {
      user:    b.id(),
      channel: Some(501),
   });
   assert!(app.redraws(Decoration::MemberName, a.id()) > before_a);
   assert!(app.redraws(Decoration::MemberName, b.id()) > before_b);
   assert_eq!(beside(app, Decoration::MemberName, a.id()), [
      "\u{1F50A}\nIn Voice Chat\nPrivate call\nAlex"
   ]);
   let moved = app.decorations(Decoration::MemberName, b.id());
   let card = moved[0].voice.as_ref().unwrap();
   assert_eq!(card.channel, 501);
   assert_eq!(card.participants, [(b.id(), None)]);
   assert_eq!(beside(app, Decoration::MemberName, b.id()), [
      "\u{1F50A}\nIn Voice Chat\nPrivate call\nRobin"
   ]);
});
