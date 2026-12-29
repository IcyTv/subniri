//! Watches the set of open toplevel windows, to tell apps from background
//! processes.
//!
//! Wayland deliberately doesn't tell clients which process owns another
//! client's window, so the portable sources (`ext-foreign-toplevel-list-v1`,
//! then `wlr-foreign-toplevel-management-v1`) only give app ids, which are
//! matched against unit names. On niri, its IPC also gives each window's pid.

use std::{collections::HashMap, sync::Arc, thread};

use iced::{
	Subscription,
	futures::{Stream, channel::mpsc},
};
use wayland_client::{
	Connection, Dispatch, EventQueue, Proxy, QueueHandle,
	backend::ObjectId,
	event_created_child,
	globals::{GlobalListContents, registry_queue_init},
	protocol::wl_registry::WlRegistry,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
	ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
	ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
	zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
	zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
	pub app_id: Option<String>,
	/// Only known from niri.
	pub pid: Option<i32>,
}

#[derive(Debug, Clone)]
pub enum Event {
	/// Every currently open window.
	Changed(Arc<[Window]>),
	/// No source is available, or the source went away.
	Unavailable,
}

pub fn subscription() -> Subscription<Event> {
	Subscription::run(watch)
}

fn watch() -> impl Stream<Item = Event> {
	let (sender, receiver) = mpsc::unbounded();
	// Both sources are blocking reads; a thread keeps them off the executor.
	let spawned = thread::Builder::new().name("window-watch".into()).spawn({
		let sender = sender.clone();
		move || run(&sender)
	});
	if let Err(error) = spawned {
		log::error!("Failed to spawn the window watcher: {error}");
		let _ = sender.unbounded_send(Event::Unavailable);
	}
	receiver
}

type Sender = mpsc::UnboundedSender<Event>;

fn run(sender: &Sender) {
	if std::env::var_os(niri_ipc::socket::SOCKET_PATH_ENV).is_some() {
		match niri::run(sender) {
			Ok(()) => return,
			Err(error) => log::warn!("niri IPC unavailable, falling back to Wayland: {error}"),
		}
	}
	if let Err(error) = toplevels::run(sender) {
		log::info!("Can't watch windows; telling apps apart by unit name only: {error}");
		let _ = sender.unbounded_send(Event::Unavailable);
	}
}

fn send(sender: &Sender, windows: impl Iterator<Item = Window>) -> bool {
	sender
		.unbounded_send(Event::Changed(windows.collect()))
		.is_ok()
}

mod niri {
	use niri_ipc::{Request, Response, socket::Socket};

	use super::*;

	/// Errors only if the event stream can't be started. Once it runs,
	/// returns when the app stops listening or niri goes away.
	pub fn run(sender: &Sender) -> std::io::Result<()> {
		let mut socket = Socket::connect()?;
		match socket.send(Request::EventStream)? {
			Ok(Response::Handled) => {}
			Ok(response) => {
				return Err(std::io::Error::other(format!(
					"unexpected response {response:?}"
				)));
			}
			Err(error) => return Err(std::io::Error::other(error)),
		}
		let mut read_event = socket.read_events();

		let mut windows = HashMap::new();
		loop {
			let event = match read_event() {
				Ok(event) => event,
				Err(error) => {
					log::warn!("niri event stream ended: {error}");
					let _ = sender.unbounded_send(Event::Unavailable);
					return Ok(());
				}
			};
			match event {
				niri_ipc::Event::WindowsChanged { windows: all } => {
					windows = all.into_iter().map(|w| (w.id, convert(w))).collect();
				}
				niri_ipc::Event::WindowOpenedOrChanged { window } => {
					let (id, window) = (window.id, convert(window));
					if windows.get(&id) == Some(&window) {
						// Focus, layout and title changes don't matter here.
						continue;
					}
					windows.insert(id, window);
				}
				niri_ipc::Event::WindowClosed { id } => {
					if windows.remove(&id).is_none() {
						continue;
					}
				}
				_ => continue,
			}
			if !send(sender, windows.values().cloned()) {
				return Ok(());
			}
		}
	}

	fn convert(window: niri_ipc::Window) -> Window {
		Window {
			app_id: window.app_id,
			pid: window.pid,
		}
	}
}

mod toplevels {
	use super::*;

	pub fn run(sender: &Sender) -> Result<(), Box<dyn std::error::Error>> {
		let connection = Connection::connect_to_env()?;
		let (globals, mut queue): (_, EventQueue<State>) = registry_queue_init(&connection)?;
		let qh = queue.handle();

		// Keep the bound global alive for as long as we listen.
		let _list = match globals.bind::<ExtForeignToplevelListV1, _, _>(&qh, 1..=1, ()) {
			Ok(list) => Global::Ext(list),
			Err(_) => Global::Wlr(
				globals
					.bind::<ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=3, ())
					.map_err(|_| "the compositor offers no foreign toplevel protocol")?,
			),
		};

		let mut state = State {
			toplevels: HashMap::new(),
			dirty: true,
			finished: false,
		};
		// Initial roundtrip, so the first snapshot already lists existing windows.
		queue.roundtrip(&mut state)?;
		loop {
			if state.dirty {
				state.dirty = false;
				let windows = state.toplevels.values().map(|app_id| Window {
					app_id: app_id.clone(),
					pid: None,
				});
				if !send(sender, windows) {
					return Ok(());
				}
			}
			if state.finished {
				return Err("the compositor stopped sending toplevels".into());
			}
			queue.blocking_dispatch(&mut state)?;
		}
	}

	enum Global {
		Ext(#[allow(dead_code)] ExtForeignToplevelListV1),
		Wlr(#[allow(dead_code)] ZwlrForeignToplevelManagerV1),
	}

	pub struct State {
		/// App ids by handle; both protocols apply them on `done`, but only
		/// the app id is tracked, so it's applied right away.
		toplevels: HashMap<ObjectId, Option<String>>,
		dirty: bool,
		finished: bool,
	}

	impl State {
		fn set_app_id(&mut self, id: ObjectId, app_id: String) {
			let slot = self.toplevels.entry(id).or_default();
			if slot.as_deref() != Some(&app_id) {
				*slot = Some(app_id);
				self.dirty = true;
			}
		}

		fn close(&mut self, id: &ObjectId) {
			if self.toplevels.remove(id).is_some() {
				self.dirty = true;
			}
		}
	}

	impl Dispatch<WlRegistry, GlobalListContents> for State {
		fn event(
			_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents,
			_: &Connection, _: &QueueHandle<Self>,
		) {
		}
	}

	impl Dispatch<ExtForeignToplevelListV1, ()> for State {
		fn event(
			state: &mut Self, _: &ExtForeignToplevelListV1,
			event: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection,
			_: &QueueHandle<Self>,
		) {
			match event {
				ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
					state.toplevels.insert(toplevel.id(), None);
					state.dirty = true;
				}
				ext_foreign_toplevel_list_v1::Event::Finished => state.finished = true,
				_ => {}
			}
		}

		event_created_child!(State, ExtForeignToplevelListV1, [
			ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
		]);
	}

	impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
		fn event(
			state: &mut Self, handle: &ExtForeignToplevelHandleV1,
			event: ext_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection,
			_: &QueueHandle<Self>,
		) {
			match event {
				ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
					state.set_app_id(handle.id(), app_id);
				}
				ext_foreign_toplevel_handle_v1::Event::Closed => {
					state.close(&handle.id());
					handle.destroy();
				}
				_ => {}
			}
		}
	}

	impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
		fn event(
			state: &mut Self, _: &ZwlrForeignToplevelManagerV1,
			event: zwlr_foreign_toplevel_manager_v1::Event, _: &(), _: &Connection,
			_: &QueueHandle<Self>,
		) {
			match event {
				zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
					state.toplevels.insert(toplevel.id(), None);
					state.dirty = true;
				}
				zwlr_foreign_toplevel_manager_v1::Event::Finished => state.finished = true,
				_ => {}
			}
		}

		event_created_child!(State, ZwlrForeignToplevelManagerV1, [
			zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
		]);
	}

	impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
		fn event(
			state: &mut Self, handle: &ZwlrForeignToplevelHandleV1,
			event: zwlr_foreign_toplevel_handle_v1::Event, _: &(), _: &Connection,
			_: &QueueHandle<Self>,
		) {
			match event {
				zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
					state.set_app_id(handle.id(), app_id);
				}
				zwlr_foreign_toplevel_handle_v1::Event::Closed => {
					state.close(&handle.id());
					handle.destroy();
				}
				_ => {}
			}
		}
	}
}
