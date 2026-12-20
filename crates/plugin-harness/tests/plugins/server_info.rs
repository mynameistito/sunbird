use std::time::Duration;

use plugin_harness::{
   Change,
   scenario,
};

scenario!(reflects_relationship_changes_on_reopen, |app| {
   let server = app.server();
   let member = app.user();
   member.befriend();
   server.member(member).nickname("Ada");
   let user = member.id();
   for (change, expected) in [
      (Change::Blocked { user }, Some("Blocked Users")),
      (Change::Ignored { user }, Some("Ignored Users")),
      (Change::Forgiven { user }, None),
   ] {
      app.change(change);
      app.press_server_action(server.id(), "Server Info");
      for tab in ["Friends", "Blocked Users", "Ignored Users"] {
         app.page().pick(0, tab);
         assert_eq!(app.page().texts().contains(&"Ada"), expected == Some(tab));
      }
   }
   assert_eq!(app.requests(), []);
});

scenario!(opens_server_details_and_switches_tabs, |app| {
   app.stale_session();
   let server = app.server();
   let friend = app.user();
   friend.befriend();
   server.member(friend).nickname("Ada");
   let other = app.user();
   other.befriend();
   let elsewhere = app.server();
   elsewhere.member(other).nickname("Grace");
   for (guild, name, ignored) in [
      (server, "Ben", false),
      (server, "Ida", true),
      (elsewhere, "Bea", false),
      (elsewhere, "Ian", true),
   ] {
      let user = app.user();
      if ignored {
         user.ignore();
      } else {
         user.block();
      }
      guild.member(user).nickname(name);
   }
   app.press_server_action(server.id(), "Server Info");
   let page = app.page();
   assert!(page.texts().contains(&"server 1"));

   for (tab, expected) in [
      ("Friends", "Ada"),
      ("Blocked Users", "Ben"),
      ("Ignored Users", "Ida"),
   ] {
      app.page().pick(0, tab);
      let members = app.page();
      assert_eq!(members.texts(), [
         "server 1",
         expected,
         "Only members cached by Discord appear here."
      ]);
   }
   app.page().pick(0, "Server Info");
   assert_eq!(app.page().texts(), page.texts());
   assert_eq!(app.requests(), []);
});

scenario!(shows_cached_counts_without_a_request, |app| {
   let server = app.server();
   let _channel = server.channel();
   server.member(app.user());

   app.press_server_action(server.id(), "Server Info");
   let page = app.page();
   assert!(
      page
         .texts()
         .windows(2)
         .any(|pair| pair == ["Channels", "1"])
   );
   assert!(page.texts().windows(2).any(|pair| pair == ["Roles", "-"]));
   assert!(
      page
         .texts()
         .iter()
         .any(|text| text.starts_with("1 member   ·"))
   );
   assert_eq!(app.requests(), []);
});

scenario!(releases_a_displaced_dialog_without_a_dismissal, |app| {
   let server = app.server();
   app.press_server_action(server.id(), "Server Info");
   let page = app.page();
   assert!(!page.released());
   page.displace();
   app.wait_until_with_timeout("Server Info releases the page", Duration::from_secs(1), |_| {
      page.released()
   });
   assert_eq!(app.requests(), []);
});

scenario!(closes_the_previous_panel_when_the_next_server_is_uncached, |app| {
   let server = app.server();
   app.press_server_action(server.id(), "Server Info");
   let previous = app.page();
   assert!(previous.texts().contains(&"server 1"));

   app.press_server_action(server.id() + 1, "Server Info");
   assert!(previous.released());
   assert!(!app.page_open());
   assert_eq!(app.toasts(), [
      "Server details are unavailable for this account."
   ]);
   assert_eq!(app.requests(), []);
});

scenario!(withholds_another_accounts_cache, |app| {
   let server = app.server();
   let friend = app.user();
   friend.befriend();
   server.member(friend).nickname("Ada");
   app.accounts(42, true);

   app.press_server_action(server.id(), "Server Info");
   assert_eq!(app.toasts(), [
      "Server details are unavailable for this account."
   ]);
   assert!(!app.page_open());
   assert_eq!(app.requests(), []);
});

scenario!(does_not_infer_the_active_account_from_a_cache, |app| {
   let server = app.server();
   app.untracked_account();
   app.press_server_action(server.id(), "Server Info");
   assert_eq!(app.toasts(), [
      "Server Info could not identify the active account."
   ]);
   assert!(!app.page_open());
   assert_eq!(app.requests(), []);
});

scenario!(closes_the_open_member_list_when_identity_is_lost, |app| {
   let server = app.server();
   let friend = app.user();
   friend.befriend();
   server.member(friend).nickname("Ada");
   app.press_server_action(server.id(), "Server Info");
   app.page().pick(0, "Friends");
   assert!(app.page().texts().contains(&"Ada"));
   app.untracked_account();
   app.wait_until_with_timeout("Server Info closes", Duration::from_secs(1), |app| {
      !app.page_open()
   });
   assert_eq!(app.requests(), []);
});
