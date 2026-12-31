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
   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
   if !matches!(app.host(), Host::Android | Host::Ios) {
      let header = app.decorations(Decoration::AuthorName, user);
      let preview = header[0].voice.as_ref().unwrap();
      assert_eq!(preview.channel, 500);
      assert_eq!(preview.participants, [user]);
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

   assert_eq!(beside(app, Decoration::MemberName, user), [STRUCK]);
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

   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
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

   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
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
      let headers = app.decorations(Decoration::AuthorName, in_server);
      assert_eq!(headers[0].voice.as_ref().unwrap().channel, channel);
      assert_eq!(card.participants, [in_server]);
   }
   app.change(Change::Presences);

   assert_eq!(beside(app, Decoration::MemberName, in_server), [""; 0]);
   assert_eq!(beside(app, Decoration::MemberName, in_call), [SPEAKER]);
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
   // The foreground changes between dispatch and the queued callback.
   // A single client at callback time cannot identify the earlier frame.
   app.switch_after_front_read(42);
   app.change(Change::Voice {
      user,
      channel: Some(498),
   });
   assert_eq!(app.decorations(Decoration::MemberName, user), [] as [Rendered; 0]);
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
   for user in [a.id(), b.id()] {
      app.change(Change::Voice {
         user,
         channel: Some(500),
      });
   }
   let drawn = app.decorations(Decoration::MemberName, a.id());
   let card = drawn[0].voice.as_ref().unwrap();
   assert_eq!(card.guild, None);
   assert_eq!(card.total, 2);
   assert_eq!(card.participants, [a.id(), b.id()]);
   let before_a = app.redraws(Decoration::MemberName, a.id());
   let before_b = app.redraws(Decoration::MemberName, b.id());
   app.change(Change::Voice {
      user:    b.id(),
      channel: Some(501),
   });
   assert!(app.redraws(Decoration::MemberName, a.id()) > before_a);
   assert!(app.redraws(Decoration::MemberName, b.id()) > before_b);
   let stayed = app.decorations(Decoration::MemberName, a.id());
   assert_eq!(stayed[0].voice.as_ref().unwrap().participants, [a.id()]);
   let moved = app.decorations(Decoration::MemberName, b.id());
   let card = moved[0].voice.as_ref().unwrap();
   assert_eq!(card.channel, 501);
   assert_eq!(card.participants, [b.id()]);
});
