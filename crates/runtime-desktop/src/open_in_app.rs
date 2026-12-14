//! Rewrites supported service URLs at the Windows shell boundary. Phoenix's
//! normal link-click path calls ShellExecuteW; intercepting that call keeps the
//! behavior independent of Discord's private GPUI link-view implementation.

use std::{
   ffi::c_void,
   ptr::NonNull,
   sync::{
      OnceLock,
      atomic::{
         AtomicPtr,
         AtomicU8,
         Ordering,
      },
   },
};

use phoenix_hook::shadowhook::{self, ShadowHook};

static HOOK: OnceLock<ShadowHook> = OnceLock::new();
static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static ENABLED: AtomicU8 = AtomicU8::new(0);

const SPOTIFY: u8 = 1 << 0;
const STEAM: u8 = 1 << 1;
const EPIC: u8 = 1 << 2;
const TIDAL: u8 = 1 << 3;
const APPLE_MUSIC: u8 = 1 << 4;
const ALL: u8 = SPOTIFY | STEAM | EPIC | TIDAL | APPLE_MUSIC;

type ShellExecute = unsafe extern "system" fn(
   hwnd: *mut c_void,
   operation: *const u16,
   file: *const u16,
   parameters: *const u16,
   directory: *const u16,
   show_cmd: i32,
) -> isize;

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn LoadLibraryW(name: *const u16) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

/// Installs once during Desktop Phoenix preparation, before a user can click
/// a message link. The actual rewrite remains off until the WASM plugin takes
/// the matching tweak.
pub fn install() {
   if HOOK.get().is_some() {
      return;
   }

   let module_name: Vec<u16> = "shell32.dll".encode_utf16().chain(Some(0)).collect();
   // SAFETY: both names are NUL-terminated and the OS owns returned module handles.
   let mut module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
   if module.is_null() {
      // SAFETY: same as above; keeping the module loaded is intentional.
      module = unsafe { LoadLibraryW(module_name.as_ptr()) };
   }
   if module.is_null() {
      log::warn!("open in app: shell32.dll was not available");
      return;
   }

   // SAFETY: module is a loaded PE module and the symbol name is NUL-terminated.
   let target = unsafe { GetProcAddress(module, b"ShellExecuteW\0".as_ptr()) };
   let Some(target) = NonNull::new(target) else {
      log::warn!("open in app: ShellExecuteW was not exported by shell32.dll");
      return;
   };

   if let Err(err) = shadowhook::init() {
      log::warn!("open in app: could not initialize the Windows hook backend: {err}");
      return;
   }

   let detour = NonNull::new(shell_execute_detour as *const () as *mut c_void)
      .expect("a function pointer is non-null");
   // SAFETY: the target is ShellExecuteW, and the detour has the same Win64 ABI.
   let hook = unsafe { ShadowHook::attach_into(target, detour, &ORIGINAL) };
   match hook {
      Ok(hook) => {
         let _ = HOOK.set(hook);
         log::info!("open in app: hooked ShellExecuteW");
      },
      Err(err) => log::warn!("open in app: could not hook ShellExecuteW: {err}"),
   }
}

/// Whether the hook was installed and can be held by the plugin.
pub fn ready() -> bool {
   HOOK.get().is_some()
}

/// Enables only the selected app integrations. Called by the host's aggregate
/// tweak state whenever a plugin takes or releases its hold.
pub fn enable(mask: u8) {
   ENABLED.store(mask & ALL, Ordering::Release);
}

unsafe extern "system" fn shell_execute_detour(
   hwnd: *mut c_void,
   operation: *const u16,
   file: *const u16,
   parameters: *const u16,
   directory: *const u16,
   show_cmd: i32,
) -> isize {
   let mask = ENABLED.load(Ordering::Acquire);
   let rewritten = if mask != 0 && !file.is_null() && parameters.is_null() {
      // SAFETY: ShellExecuteW receives a NUL-terminated UTF-16 file argument.
      unsafe { read_wide(file, 32_768) }
         .and_then(|url| rewrite_url(&url, mask))
         .map(|url| url.encode_utf16().chain(Some(0)).collect::<Vec<_>>())
   } else {
      None
   };
   let file = rewritten.as_ref().map_or(file, |value| value.as_ptr());

   let original = ORIGINAL.load(Ordering::Acquire);
   if original.is_null() {
      // SE_ERR_ACCESSDENIED. This can only occur during a failed/incomplete hook installation.
      return 5;
   }

   // SAFETY: ShadowHook populated ORIGINAL with ShellExecuteW's trampoline.
   let original: ShellExecute = unsafe { std::mem::transmute(original) };
   // SAFETY: all pointers are forwarded unchanged except for the temporary
   // UTF-16 string, which remains alive for this synchronous call.
   unsafe { original(hwnd, operation, file, parameters, directory, show_cmd) }
}

unsafe fn read_wide(value: *const u16, max: usize) -> Option<String> {
   let mut len = 0;
   // SAFETY: the caller passes ShellExecuteW's readable NUL-terminated string.
   while len < max && unsafe { *value.add(len) } != 0 {
      len += 1;
   }
   if len == max {
      return None;
   }
   // SAFETY: the scan above established a readable sequence ending at NUL.
   String::from_utf16(unsafe { std::slice::from_raw_parts(value, len) }).ok()
}

fn split_https(url: &str) -> Option<(&str, &str)> {
   if url.bytes().any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace()) {
      return None;
   }
   let rest = url.strip_prefix("https://")?;
   let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
   let host = &rest[..end];
   if host.is_empty() || host.contains(['@', ':']) {
      return None;
   }
   Some((host, &rest[end..]))
}

fn valid_id(id: &str) -> bool {
   !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn rewrite_url(url: &str, mask: u8) -> Option<String> {
   let (host, path) = split_https(url)?;
   let host = host.to_ascii_lowercase();

   if mask & SPOTIFY != 0 && host == "open.spotify.com" {
      let mut parts = path.trim_start_matches('/').split('/');
      let mut kind = parts.next()?;
      if kind.starts_with("intl-") {
         kind = parts.next()?;
      }
      if !matches!(kind, "track" | "album" | "artist" | "playlist" | "user" | "episode" | "prerelease") {
         return None;
      }
      let id = parts.next()?.split(['?', '#']).next()?;
      return valid_id(id).then(|| format!("spotify://{kind}/{id}"));
   }

   if mask & STEAM != 0
      && matches!(host.as_str(), "steamcommunity.com" | "help.steampowered.com" | "store.steampowered.com")
   {
      return Some(format!("steam://openurl/{url}"));
   }

   if mask & EPIC != 0 && host == "store.epicgames.com" {
      let path = path.trim_start_matches('/');
      if !path.is_empty() {
         return Some(format!("com.epicgames.launcher://store/{path}"));
      }
      return None;
   }

   if mask & TIDAL != 0 && matches!(host.as_str(), "tidal.com" | "listen.tidal.com") {
      let mut parts = path.trim_start_matches('/').split('/');
      let mut kind = parts.next()?;
      if kind == "browse" {
         kind = parts.next()?;
      }
      if !matches!(kind, "track" | "album" | "artist" | "playlist" | "user" | "video" | "mix") {
         return None;
      }
      let id = parts.next()?.split(['?', '#']).next()?;
      return valid_id(id).then(|| format!("tidal://{kind}/{id}"));
   }

   if mask & APPLE_MUSIC != 0 && matches!(host.as_str(), "music.apple.com" | "geo.music.apple.com") {
      let mut parts = path.trim_start_matches('/').split('/');
      let country = parts.next()?;
      if country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_alphabetic()) {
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
      return Some(match id {
         Some(id) => format!("itunes://music.apple.com/us/{kind}/{name}/{id}"),
         None => format!("itunes://music.apple.com/us/{kind}/{name}"),
      });
   }

   None
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn rewrites_only_enabled_service_hosts() {
      assert_eq!(
         rewrite_url("https://open.spotify.com/intl-de/track/abc123?si=xyz", SPOTIFY).as_deref(),
         Some("spotify://track/abc123")
      );
      assert_eq!(
         rewrite_url("https://store.steampowered.com/app/10", STEAM).as_deref(),
         Some("steam://openurl/https://store.steampowered.com/app/10")
      );
      assert_eq!(
         rewrite_url("https://store.epicgames.com/en-US/p/game", EPIC).as_deref(),
         Some("com.epicgames.launcher://store/en-US/p/game")
      );
      assert_eq!(
         rewrite_url("https://listen.tidal.com/browse/track/0123", TIDAL).as_deref(),
         Some("tidal://track/0123")
      );
      assert_eq!(
         rewrite_url("https://music.apple.com/de/album/name/123", APPLE_MUSIC).as_deref(),
         Some("itunes://music.apple.com/us/album/name/123")
      );
      assert!(rewrite_url("https://open.spotify.com/track/abc123", STEAM).is_none());
      assert!(rewrite_url("https://evil.example/track/abc123", ALL).is_none());
      assert!(rewrite_url("https://open.spotify.com.evil.example/track/abc123", ALL).is_none());
   }
}
