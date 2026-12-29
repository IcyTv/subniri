//! Classifies processes into apps, background services, system services and
//! kernel threads, from their cgroup and the set of open windows.
//!
//! systemd puts each graphical app a launcher starts into its own unit under
//! `app.slice`, named `app[-<launcher>]-<app id>-<random>.scope` (or
//! `…@<random>.service`) per the XDG/systemd desktop conventions. The cgroup
//! therefore groups an app's processes and usually names the app. Whether such
//! a unit is an *app* or a background helper (a tray daemon, say) is decided
//! by whether it shows a window.

use std::{collections::HashMap, sync::Arc};

use freedesktop_desktop_entry::{
	DesktopEntry, Iter, default_paths, find_app_by_id, get_languages_from_env, unicase::Ascii,
};

/// The process list's sections, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum Category {
	App,
	Background,
	System,
	Kernel,
}

impl Category {
	pub fn name(self) -> &'static str {
		match self {
			Self::App => "Apps",
			Self::Background => "Background",
			Self::System => "System",
			Self::Kernel => "Kernel",
		}
	}
}

/// Where a cgroup sits in systemd's hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slice {
	/// Under the user manager's `app.slice`: launched apps, and user services
	/// that put themselves there.
	UserApp,
	/// Elsewhere under `user.slice`: `session.slice`, `background.slice`,
	/// login session scopes, …
	User,
	/// `system.slice`, `init.scope`, `machine.slice`, …
	System,
	/// The root cgroup: kernel threads, or processes in a container without
	/// cgroup namespacing.
	Root,
}

impl Slice {
	pub fn of(path: &str) -> Self {
		if path == "/" {
			return Self::Root;
		}
		if !path.starts_with("/user.slice") {
			return Self::System;
		}
		let mut segments = path.split('/');
		if segments.any(|segment| segment.starts_with("user@") && segment.ends_with(".service"))
			&& segments.next() == Some("app.slice")
		{
			Self::UserApp
		} else {
			Self::User
		}
	}
}

/// The ids an XDG-style unit name (the last segment of `path`) may refer to,
/// most likely first. Empty for units that don't follow the convention.
pub fn unit_app_candidates(path: &str) -> Vec<String> {
	let unit = path.rsplit('/').next().unwrap_or(path);
	let Some(rest) = unit.strip_prefix("app-") else {
		return Vec::new();
	};
	let rest = if let Some(rest) = rest.strip_suffix(".scope") {
		// The random suffix is mandatory for scopes.
		match rest.rsplit_once('-') {
			Some((rest, _random)) => rest,
			None => return Vec::new(),
		}
	} else if let Some(rest) = rest.strip_suffix(".service") {
		rest.split_once('@').map_or(rest, |(rest, _random)| rest)
	} else {
		return Vec::new();
	};

	// Unescaped dashes separate the launcher from the app id, whose own dashes
	// should be escaped as `\x2d`. Not every launcher escapes them, so the
	// segments after the launcher are joined back together.
	let segments = rest.split('-').map(unescape).collect::<Vec<_>>();
	match segments.as_slice() {
		[] => Vec::new(),
		[id] => vec![id.clone()],
		[launcher, id @ ..] => {
			let mut candidates = vec![id.join("-"), segments.join("-")];
			// Some apps misuse the launcher field for themselves, e.g.
			// `app-ghostty-surface-transient-<n>.scope`. With only two segments
			// the first is most likely a real launcher, such as `niri`.
			if id.len() >= 2 {
				candidates.push(launcher.clone());
			}
			candidates
		}
	}
}

/// Undoes systemd's `\xNN` unit name escaping.
fn unescape(segment: &str) -> String {
	let mut out = Vec::with_capacity(segment.len());
	let bytes = segment.as_bytes();
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'\\'
			&& bytes.get(i + 1) == Some(&b'x')
			&& let Some(byte) = bytes
				.get(i + 2..i + 4)
				.and_then(|hex| std::str::from_utf8(hex).ok())
				.and_then(|hex| u8::from_str_radix(hex, 16).ok())
		{
			out.push(byte);
			i += 4;
		} else {
			out.push(bytes[i]);
			i += 1;
		}
	}
	String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug)]
pub struct App {
	/// The desktop entry id, or the raw app id if no entry matched.
	pub id: Box<str>,
}

impl App {
	/// Ids are compared case-insensitively: unmatched raw ids from different
	/// sources (window `app_id`s, unit names) often differ only in case.
	pub fn same(&self, other: &Self) -> bool {
		self.id.eq_ignore_ascii_case(&other.id)
	}
}

/// Maps app ids from unit names and windows to desktop entries.
pub struct Desktop {
	entries: Vec<DesktopEntry>,
	/// Lookups by raw id, including misses.
	cache: HashMap<Box<str>, Option<Arc<App>>>,
}

impl Desktop {
	pub fn load() -> Self {
		let locales = get_languages_from_env();
		let entries = Iter::new(default_paths()).entries(Some(&locales)).collect();
		Self {
			entries,
			cache: HashMap::new(),
		}
	}

	/// The app with a desktop entry matching `id`, if any.
	pub fn find(&mut self, id: &str) -> Option<Arc<App>> {
		if let Some(app) = self.cache.get(id) {
			return app.clone();
		}
		let app = find_app_by_id(&self.entries, Ascii::new(id)).map(|entry| {
			Arc::new(App {
				id: entry.appid.as_str().into(),
			})
		});
		self.cache.insert(id.into(), app.clone());
		app
	}

	/// Like [`Self::find`], but falls back to an app named after `id`.
	pub fn find_or_raw(&mut self, id: &str) -> Arc<App> {
		self.find(id).unwrap_or_else(|| {
			let app = Arc::new(App { id: id.into() });
			self.cache.insert(id.into(), Some(app.clone()));
			app
		})
	}

	/// The app a unit is named after: the first candidate with a desktop
	/// entry, else the most likely candidate as a raw id.
	pub fn unit_app(&mut self, path: &str) -> Option<Arc<App>> {
		let candidates = unit_app_candidates(path);
		candidates
			.iter()
			.find_map(|id| self.find(id))
			.or_else(|| candidates.first().map(|id| self.find_or_raw(id)))
	}
}

/// A cgroup some live process is in.
#[derive(Debug)]
pub struct Unit {
	pub path: Box<str>,
	pub slice: Slice,
	/// The app the unit name refers to.
	pub named_app: Option<Arc<App>>,
	/// The app whose window this unit shows, if any.
	pub window_app: Option<Arc<App>>,
}

impl Unit {
	pub fn new(path: &str, desktop: &mut Desktop) -> Self {
		let slice = Slice::of(path);
		Self {
			path: path.into(),
			slice,
			named_app: match slice {
				Slice::UserApp | Slice::User => desktop.unit_app(path),
				Slice::System | Slice::Root => None,
			},
			window_app: None,
		}
	}

	/// Whether the unit is a scope or `app-…` unit dedicated to one app, as
	/// opposed to a service that may have spawned several apps without
	/// giving them their own units (a compositor, say).
	pub fn is_dedicated(&self) -> bool {
		self.path.ends_with(".scope") || self.named_app.is_some()
	}

	/// Whether this is a service manager's own cgroup: systemd puts pid 1
	/// and each `systemd --user` instance in an `init.scope`, a name it
	/// hardcodes. Without systemd, no unit matches.
	pub fn is_service_manager(&self) -> bool {
		self.path.rsplit('/').next() == Some("init.scope")
	}

	/// `windows_known` is false when no window source is available: then an
	/// app-named unit under `app.slice` counts as an app even without a
	/// window, since there is no way to tell.
	pub fn category(&self, windows_known: bool) -> (Category, Option<&Arc<App>>) {
		if let Some(app) = &self.window_app {
			return (Category::App, Some(app));
		}
		match self.slice {
			Slice::UserApp if !windows_known && self.named_app.is_some() => {
				(Category::App, self.named_app.as_ref())
			}
			Slice::UserApp | Slice::User => (Category::Background, None),
			Slice::System | Slice::Root => (Category::System, None),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const USER: &str = "/user.slice/user-1000.slice/user@1000.service";

	#[test]
	fn classifies_slices() {
		assert_eq!(Slice::of("/"), Slice::Root);
		assert_eq!(Slice::of("/init.scope"), Slice::System);
		assert_eq!(Slice::of("/system.slice/sshd.service"), Slice::System);
		assert_eq!(
			Slice::of(&format!("{USER}/app.slice/app-niri-helium-1.scope")),
			Slice::UserApp
		);
		assert_eq!(
			Slice::of(&format!("{USER}/session.slice/niri.service")),
			Slice::User
		);
		assert_eq!(Slice::of(&format!("{USER}/init.scope")), Slice::User);
		assert_eq!(
			Slice::of("/user.slice/user-1000.slice/session-2.scope"),
			Slice::User
		);
	}

	#[test]
	fn detects_service_managers() {
		let mut desktop = Desktop {
			entries: Vec::new(),
			cache: HashMap::new(),
		};
		let mut manager = |path: &str| Unit::new(path, &mut desktop).is_service_manager();
		assert!(manager("/init.scope"));
		assert!(manager(&format!("{USER}/init.scope")));
		assert!(!manager(&format!("{USER}/session.slice/niri.service")));
		assert!(!manager("/"));
	}

	fn candidates(unit: &str) -> Vec<String> {
		unit_app_candidates(&format!("{USER}/app.slice/{unit}"))
	}

	#[test]
	fn parses_unit_names() {
		assert_eq!(
			candidates("app-niri-helium-1234.scope"),
			["helium", "niri-helium"]
		);
		assert_eq!(
			candidates("app-flatpak-org.mozilla.firefox-1234.scope")[0],
			"org.mozilla.firefox"
		);
		assert_eq!(
			candidates("app-gnome-google\\x2dchrome-99.scope")[0],
			"google-chrome"
		);
		assert_eq!(candidates("app-firefox-1234.scope"), ["firefox"]);
		assert_eq!(
			candidates("app-gnome-org.gnome.Nautilus@abc.service")[0],
			"org.gnome.Nautilus"
		);
		assert_eq!(candidates("app-foo.service"), ["foo"]);
		assert_eq!(
			candidates("app-ghostty-surface-transient-1328830.scope"),
			["surface-transient", "ghostty-surface-transient", "ghostty"]
		);
		assert!(candidates("polarbar.service").is_empty());
		assert!(candidates("app-1234.scope").is_empty());
	}
}
