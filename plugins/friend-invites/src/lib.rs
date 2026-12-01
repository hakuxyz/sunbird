use std::cell::RefCell;

use exports::sunbird::plugin::commands_handler::Outcome;
use sunbird::plugin::{
   commands::{
      Command,
      register,
   },
   discord::{
      Response,
      get,
   },
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   ui::{
      Align,
      Choice,
      Component,
      Mounted,
      Node,
      Space,
      Stack,
      Text,
      TextStyle,
      choose,
      copy,
      open_page,
      toast,
   },
};

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Create,
   List,
   Revoke,
}

struct Invite {
   code:     String,
   expires:  Option<String>,
   max_uses: Option<i64>,
   uses:     Option<i64>,
}

thread_local! {
   static COMMANDS: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
   static PAGE: RefCell<Option<Mounted>> = const { RefCell::new(None) };
}

fn parse_invite(value: &Value) -> Option<Invite> {
   let code = value.get("code")?.text()?;
   if code.is_empty() {
      return None;
   }
   Some(Invite {
      code,
      expires: value
         .get("expires_at")
         .and_then(|field| field.text())
         .filter(|text| !text.is_empty() && text != "null"),
      max_uses: value.get("max_uses").and_then(number_i64),
      uses: value.get("uses").and_then(number_i64),
   })
}

fn number_i64(value: &Value) -> Option<i64> {
   value
      .integer()
      .or_else(|| value.number().map(|n| n as i64))
      .or_else(|| value.text().and_then(|text| text.parse::<i64>().ok()))
}

fn format_invite(invite: &Invite) -> String {
   let uses = match (invite.uses, invite.max_uses) {
      (Some(uses), Some(max)) if max > 0 => format!("{uses}/{max} uses"),
      (Some(uses), _) => format!("{uses} uses"),
      _ => "uses unknown".to_owned(),
   };
   let expires = invite
      .expires
      .as_deref()
      .map(|value| format!("expires {value}"))
      .unwrap_or_else(|| "never expires".to_owned());
   format!("discord.gg/{} ({uses}, {expires})", invite.code)
}

fn parse_create_args(args: &str) -> (Option<u32>, Option<u32>) {
   let mut max_age = None;
   let mut max_uses = None;
   for part in args.split_whitespace() {
      let Some((key, value)) = part.split_once('=') else {
         continue;
      };
      let Ok(parsed) = value.parse::<u32>() else {
         continue;
      };
      match key {
         "max_age" | "max-age" => max_age = Some(parsed),
         "max_uses" | "max-uses" => max_uses = Some(parsed),
         _ => {},
      }
   }
   (max_age, max_uses)
}

fn create_body(args: &str) -> String {
   let (max_age, max_uses) = parse_create_args(args);
   let mut fields = Vec::new();
   if let Some(value) = max_age {
      fields.push(format!("\"max_age\":{value}"));
   }
   if let Some(value) = max_uses {
      fields.push(format!("\"max_uses\":{value}"));
   }
   format!("{{{}}}", fields.join(","))
}

fn response_error(prefix: &str, response: &Response) -> String {
   let detail = Value::parse(&response.body)
      .and_then(|value| value.get("message").and_then(|field| field.text()))
      .or_else(|| {
         Value::parse(&response.body)
            .and_then(|value| value.get("retry_after").and_then(|field| field.number()))
            .map(|seconds| format!("retry after {seconds}s"))
      });
   match detail {
      Some(message) if !message.is_empty() => format!("{prefix} (HTTP {}: {message})", response.status),
      _ => format!("{prefix} (HTTP {})", response.status),
   }
}

fn request_error(prefix: &str, err: impl std::fmt::Debug) -> String {
   write(Level::Warn, &format!("friend-invites: {prefix}: {err:?}"));
   format!("{prefix}. Check your connection and try again.")
}

fn ensure_success(prefix: &str, response: &Response) -> Result<(), String> {
   if (200..300).contains(&response.status) {
      Ok(())
   } else {
      Err(response_error(prefix, response))
   }
}

async fn create_invite(args: &str) -> Outcome {
   let request = Write {
      method: WriteMethod::Post,
      path:   "/users/@me/invites".to_owned(),
      body:   Some(create_body(args)),
   };
   let response = match send(request).await {
      Ok(response) => response,
      Err(err) => return Outcome::Reply(request_error("Could not create friend invite", err)),
   };
   if let Err(message) = ensure_success("Could not create friend invite", &response) {
      return Outcome::Reply(message);
   }
   let Some(value) = Value::parse(&response.body) else {
      return Outcome::Reply("Could not read the created invite.".to_owned());
   };
   let Some(invite) = parse_invite(&value) else {
      return Outcome::Reply("Friend invite created, but its details could not be read.".to_owned());
   };
   let link = format!("discord.gg/{}", invite.code);
   copy(&link);
   toast("Friend invite copied to clipboard");
   Outcome::Reply(format!("Created friend invite: {}", format_invite(&invite)))
}

async fn list_invites() -> Outcome {
   let response = match get("/users/@me/invites".to_owned()).await {
      Ok(response) => response,
      Err(err) => return Outcome::Reply(request_error("Could not load friend invites", err)),
   };
   if let Err(message) = ensure_success("Could not load friend invites", &response) {
      return Outcome::Reply(message);
   }
   let Some(value) = Value::parse(&response.body) else {
      return Outcome::Reply("Could not read friend invites.".to_owned());
   };
   let items = value.items();
   if items.is_empty() {
      return Outcome::Reply("No active friend invites.".to_owned());
   }
   let mut lines = Vec::new();
   for (index, item) in items.iter().enumerate() {
      if let Some(invite) = parse_invite(item) {
         lines.push(format!("{}. {}", index + 1, format_invite(&invite)));
      }
   }
   if lines.is_empty() {
      return Outcome::Reply("No readable friend invites were returned.".to_owned());
   }
   let text = lines.join("\n");
   show_list_page(&text);
   Outcome::Reply(format!("Found {} friend invite(s).", lines.len()))
}

fn show_list_page(text: &str) {
   let root = match Node::create(9000, &Component::Column(Stack {
      gap:   Space::Sm,
      align: Align::Start,
      wrap:  false,
   })) {
      Ok(node) => node,
      Err(_) => return,
   };
   let body = match Node::create(9001, &Component::Text(Text {
      value: text.to_owned(),
      style: TextStyle::Code,
      color: None,
   })) {
      Ok(node) => node,
      Err(_) => return,
   };
   root.insert(&body, None);
   if let Ok(mounted) = open_page("Friend Invites".to_owned(), &root) {
      PAGE.set(Some(mounted));
   }
}

async fn revoke_invite(args: &str) -> Outcome {
   let code = args.split_whitespace().next().unwrap_or_default().trim();
   if code.is_empty() {
      return revoke_all().await;
   }
   let confirmed = choose(
      Some("Revoke friend invite".to_owned()),
      Some("Revoke this friend invite?".to_owned()),
      vec![
         Choice { label: "Revoke".to_owned(), icon: None, danger: true },
         Choice { label: "Cancel".to_owned(), icon: None, danger: false },
      ],
   )
   .await;
   if confirmed != Some(0) {
      return Outcome::Reply("Cancelled.".to_owned());
   }
   let request = Write {
      method: WriteMethod::Delete,
      path:   format!("/users/@me/invites/{code}"),
      body:   None,
   };
   let response = match send(request).await {
      Ok(response) => response,
      Err(err) => return Outcome::Reply(request_error("Could not revoke friend invite", err)),
   };
   if let Err(message) = ensure_success("Could not revoke friend invite", &response) {
      return Outcome::Reply(message);
   }
   toast("Friend invite revoked");
   Outcome::Reply("Friend invite revoked.".to_owned())
}

async fn revoke_all() -> Outcome {
   let confirmed = choose(
      Some("Revoke all friend invites".to_owned()),
      Some("This will revoke all active friend invites. Continue?".to_owned()),
      vec![
         Choice { label: "Revoke all".to_owned(), icon: None, danger: true },
         Choice { label: "Cancel".to_owned(), icon: None, danger: false },
      ],
   )
   .await;
   if confirmed != Some(0) {
      return Outcome::Reply("Cancelled.".to_owned());
   }
   let request = Write {
      method: WriteMethod::Delete,
      path:   "/users/@me/invites".to_owned(),
      body:   None,
   };
   let response = match send(request).await {
      Ok(response) => response,
      Err(err) => return Outcome::Reply(request_error("Could not revoke friend invites", err)),
   };
   if let Err(message) = ensure_success("Could not revoke friend invites", &response) {
      return Outcome::Reply(message);
   }
   toast("Friend invites revoked");
   Outcome::Reply("All friend invites revoked.".to_owned())
}

struct FriendInvites;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [discord_write],
   description: "Creates, lists, and revokes friend invite links",
   version: "1.0.0",
   author: "sunbird contributors",
)]
impl Plugin for FriendInvites {
   async fn init() -> Result<(), String> {
      let mut commands = Vec::new();
      commands.push(
         register(Hook::Create.into(), "friend-invite-create", "Create a friend invite link", None)
            .map_err(|err| err.name().to_owned())?,
      );
      commands.push(
         register(Hook::List.into(), "friend-invite-list", "List active friend invite links", None)
            .map_err(|err| err.name().to_owned())?,
      );
      commands.push(
         register(Hook::Revoke.into(), "friend-invite-revoke", "Revoke a friend invite, or all if no code is given", None)
            .map_err(|err| err.name().to_owned())?,
      );
      COMMANDS.set(Some(commands));
      Ok(())
   }

   async fn command(tag: Hook, args: String, _place: sunbird::plugin::types::Place) -> Outcome {
      match tag {
         Hook::Create => create_invite(&args).await,
         Hook::List => list_invites().await,
         Hook::Revoke => revoke_invite(&args).await,
      }
   }
}
