use std::cell::RefCell;

use sunbird::plugin::{
   http::{
      Method as HttpMethod,
      Request as HttpRequest,
      fetch,
   },
   entities::Message,
   types::Icon,
   ui::{
      Action,
      Choice,
      MessageAction,
      add_message_action,
      open_url,
      toast,
   },
   tweaks::{
      Held,
      take,
   },
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(key = "spotify", title = "Spotify", description = "Open Spotify links in the Spotify app", default = true)]
   spotify: bool,
   #[setting(key = "steam", title = "Steam", description = "Open Steam links in the Steam app", default = true)]
   steam: bool,
   #[setting(key = "epic", title = "Epic Games", description = "Open Epic Games Store links in the Epic Games Launcher", default = true)]
   epic: bool,
   #[setting(key = "tidal", title = "Tidal", description = "Open Tidal links in the Tidal app", default = true)]
   tidal: bool,
   #[setting(key = "itunes", title = "Apple Music", description = "Open Apple Music links in the Music app", default = true)]
   itunes: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Service {
   Spotify,
   Steam,
   Epic,
   Tidal,
   Itunes,
}

impl Service {
   const ALL: [Self; 5] = [Self::Spotify, Self::Steam, Self::Epic, Self::Tidal, Self::Itunes];

   const fn label(self) -> &'static str {
      match self {
         Self::Spotify => "Spotify",
         Self::Steam => "Steam",
         Self::Epic => "Epic Games",
         Self::Tidal => "Tidal",
         Self::Itunes => "Apple Music",
      }
   }

   const fn enabled(self, options: &Options) -> bool {
      match self {
         Self::Spotify => options.spotify,
         Self::Steam => options.steam,
         Self::Epic => options.epic,
         Self::Tidal => options.tidal,
         Self::Itunes => options.itunes,
      }
   }

   fn from_child(child: Option<u32>) -> Option<Self> {
      Self::ALL.get(child.unwrap_or(0) as usize).copied()
   }
}

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

fn split_url(url: &str) -> Option<(&str, &str)> {
   let rest = url.strip_prefix("https://")?;
   let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
   Some((&rest[..end], &rest[end..]))
}

fn clean_link(candidate: &str) -> Option<&str> {
   let candidate = candidate.trim_start_matches('<');
   let candidate = candidate.trim_end_matches(['.', ',', '!', '?', ';', ':', ')', ']', '}', '>']);
   candidate.starts_with("https://").then_some(candidate)
}

fn links(text: &str) -> impl Iterator<Item = &str> {
   text.split_whitespace().filter_map(clean_link)
}

fn service_url(service: Service, url: &str) -> Option<String> {
   let (host, path) = split_url(url)?;
   let host = host.to_ascii_lowercase();

   match service {
      Service::Spotify => {
         if host != "open.spotify.com" {
            return None;
         }
         let mut parts = path.trim_start_matches('/').split('/');
         let mut kind = parts.next()?;
         if kind.starts_with("intl-") {
            kind = parts.next()?;
         }
         if !matches!(kind, "track" | "album" | "artist" | "playlist" | "user" | "episode" | "prerelease") {
            return None;
         }
         let id = parts.next()?.split(['?', '#']).next()?;
         (!id.is_empty()).then(|| format!("spotify://{kind}/{id}"))
      },
      Service::Steam => {
         if !matches!(host.as_str(), "steamcommunity.com" | "help.steampowered.com" | "store.steampowered.com") {
            return None;
         }
         Some(format!("steam://openurl/{url}"))
      },
      Service::Epic => {
         if host != "store.epicgames.com" {
            return None;
         }
         let store_path = path.trim_start_matches('/');
         (!store_path.is_empty()).then(|| format!("com.epicgames.launcher://store/{store_path}"))
      },
      Service::Tidal => {
         if !matches!(host.as_str(), "tidal.com" | "listen.tidal.com") {
            return None;
         }
         let mut parts = path.trim_start_matches('/').split('/');
         let mut kind = parts.next()?;
         if kind == "browse" {
            kind = parts.next()?;
         }
         if !matches!(kind, "track" | "album" | "artist" | "playlist" | "user" | "video" | "mix") {
            return None;
         }
         let id = parts.next()?.split(['?', '#']).next()?;
         (!id.is_empty()).then(|| format!("tidal://{kind}/{id}"))
      },
      Service::Itunes => {
         if !matches!(host.as_str(), "music.apple.com" | "geo.music.apple.com") {
            return None;
         }
         let mut parts = path.trim_start_matches('/').split('/');
         let country = parts.next()?;
         if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
         }
         let kind = parts.next()?;
         if !matches!(kind, "album" | "artist" | "playlist" | "song" | "curator") {
            return None;
         }
         let name = parts.next()?.split(['?', '#']).next()?;
         if name.is_empty() {
            return None;
         }
         let id = parts.next().and_then(|part| part.split(['?', '#']).next()).filter(|part| !part.is_empty());
         Some(match id {
            Some(id) => format!("itunes://music.apple.com/us/{kind}/{name}/{id}"),
            None => format!("itunes://music.apple.com/us/{kind}/{name}"),
         })
      },
   }
}

fn shortlink_service(url: &str) -> Option<Service> {
   let (host, _) = split_url(url)?;
   match host.to_ascii_lowercase().as_str() {
      "spotify.link" => Some(Service::Spotify),
      "s.team" => Some(Service::Steam),
      _ => None,
   }
}

async fn resolve_shortlink(initial: &str) -> Option<String> {
   let mut current = initial.to_owned();
   for _ in 0..5 {
      let response = fetch(HttpRequest {
         method: HttpMethod::Head,
         url: current.clone(),
         headers: vec![],
         body: None,
      })
      .await
      .ok()?;
      if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
         return None;
      }
      let next = response.headers.iter()
         .find(|(name, _)| name.eq_ignore_ascii_case("location"))
         .map(|(_, value)| value.trim().to_owned())?;
      if !next.starts_with("https://") {
         return None;
      }
      let (host, _) = split_url(&next)?;
      if !matches!(host.to_ascii_lowercase().as_str(),
         "spotify.link" | "open.spotify.com" | "s.team" |
         "steamcommunity.com" | "help.steampowered.com" | "store.steampowered.com") {
         return None;
      }
      current = next;
      if service_url(Service::Spotify, &current).is_some()
         || service_url(Service::Steam, &current).is_some()
      {
         return Some(current);
      }
   }
   None
}

fn find_link(text: &str, service: Service) -> Option<String> {
   links(text).find(|url| service_url(service, url).is_some() || shortlink_service(url) == Some(service))
      .map(str::to_owned)
}

fn has_supported_link(message: &Message, options: &Options) -> bool {
   let Some(text) = message.content() else {
      return false;
   };
   Service::ALL.iter().any(|service| {
      service.enabled(options) && find_link(&text, *service).is_some()
   })
}

struct OpenInApp;

#[sunbird_sdk::plugin(
   platform: "windows",
   settings: Options,
   grants: [http],
   description: "Opens supported Spotify, Steam, Epic Games, Tidal and Apple Music links in their desktop apps when clicked",
   version: "0.2.0",
   author: "Sunbird contributors",
)]
impl Plugin for OpenInApp {
   async fn init() -> Result<(), String> {
      let options = Options::load();
      let mask = u8::from(options.spotify)
         | (u8::from(options.steam) << 1)
         | (u8::from(options.epic) << 2)
         | (u8::from(options.tidal) << 3)
         | (u8::from(options.itunes) << 4);
      if mask != 0 {
         match take(&format!("open-in-app:{mask}")) {
            Ok(held) => HELD.set(Some(held)),
            Err(err) => toast(&format!("Automatic link opening is unavailable: {}", err.name())),
         }
      }

      let action = add_message_action(0, &MessageAction {
         row: Choice {
            label: "Open link in app".to_owned(),
            icon: Some(Icon::Mana("ExternalLink".to_owned())),
            danger: false,
         },
         priority: 0,
         conditional: true,
         children: Service::ALL.iter().map(|service| Choice {
            label: service.label().to_owned(),
            icon: None,
            danger: false,
         }).collect(),
      }).map_err(|err| err.name())?;
      ACTION.set(Some(action));
      Ok(())
   }

   fn action_visible(_tag: u32, message: &Message) -> bool {
      has_supported_link(message, &Options::load())
   }

   async fn message_action(_tag: u32, child: Option<u32>, message: &Message) {
      let Some(service) = Service::from_child(child) else {
         return;
      };
      let options = Options::load();
      if !service.enabled(&options) {
         toast(&format!("{} integration is disabled in plugin settings", service.label()));
         return;
      }
      let Some(text) = message.content() else {
         return;
      };
      let Some(mut url) = find_link(&text, service) else {
         toast(&format!("No {} link found in this message", service.label()));
         return;
      };

      if shortlink_service(&url) == Some(service) {
         match resolve_shortlink(&url).await {
            Some(resolved) => url = resolved,
            None => {
               let _ = sunbird::plugin::http::open_url(&url);
               toast("Couldn't resolve short link; opened it in your browser");
               return;
            },
         }
      }

      let Some(target) = service_url(service, &url) else {
         toast("This link format isn't supported");
         return;
      };
      match open_url(&target) {
         Ok(()) => toast(&format!("Opening in {}", service.label())),
         Err(err) => toast(&format!("Couldn't open {}: {}", service.label(), err.name())),
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn converts_supported_links() {
      assert_eq!(
         service_url(Service::Spotify, "https://open.spotify.com/intl-de/track/abc?si=xyz").as_deref(),
         Some("spotify://track/abc")
      );
      assert_eq!(
         service_url(Service::Steam, "https://steamcommunity.com/id/example").as_deref(),
         Some("steam://openurl/https://steamcommunity.com/id/example")
      );
      assert_eq!(
         service_url(Service::Epic, "https://store.epicgames.com/en-US/p/game").as_deref(),
         Some("com.epicgames.launcher://store/en-US/p/game")
      );
      assert_eq!(
         service_url(Service::Tidal, "https://listen.tidal.com/browse/track/0123").as_deref(),
         Some("tidal://track/0123")
      );
      assert_eq!(
         service_url(Service::Itunes, "https://music.apple.com/de/album/name/123").as_deref(),
         Some("itunes://music.apple.com/us/album/name/123")
      );
   }

   #[test]
   fn rejects_unrelated_hosts() {
      assert!(service_url(Service::Spotify, "https://evil.example/track/abc").is_none());
      assert!(service_url(Service::Steam, "https://steamcommunity.com.evil.example/profile").is_none());
      assert!(service_url(Service::Epic, "https://example.com/store/game").is_none());
   }
}
