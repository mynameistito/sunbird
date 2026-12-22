use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Message,
   Server,
   User,
   scenario,
};

const RED: u32 = 0x00FF_0000;
const BLUE: u32 = 0x0000_00FF;
/// 30% of a color, the default strength.
const SOFT: u32 = 77 << 24;

/// Draws a message `user` sent in a channel of `server`, and returns what its
/// text is tinted.
fn tint(app: &App, server: Server, user: User) -> Option<u32> {
   let message = Message::new(900)
      .by(user.id())
      .in_channel(server.channel().id())
      .saying("hi");
   app.draw_message(&message);
   app.decorations(Decoration::MessageText, 900)
      .iter()
      .find_map(|drawn| drawn.tint)
}

scenario!(tints_a_message_with_its_authors_top_colored_role, |app| {
   let (server, user) = (app.server(), app.user());
   let _member = server
      .member(user)
      .with_role(server.role(1, BLUE))
      .with_role(server.role(2, RED))
      .with_role(server.role(3, 0));

   assert_eq!(tint(app, server, user), Some(SOFT | RED));
});

scenario!(leaves_authors_without_a_colored_role_alone, |app| {
   let (server, user) = (app.server(), app.user());
   let _unheld = server.role(1, RED);
   let _member = server.member(user);

   assert_eq!(tint(app, server, user), None);
});

scenario!(tints_as_strongly_as_set, |app| {
   let (server, user) = (app.server(), app.user());
   let _member = server.member(user).with_role(server.role(1, RED));

   app.setting("messageSaturation").number(100.0);
   assert_eq!(tint(app, server, user), Some(0xFF00_0000 | RED));

   app.setting("colorChatMessages").switch(false);
   assert_eq!(tint(app, server, user), None);
});
