//! Systemd units of one scope.
//!
//! [`Units::new`] lists the units once. A unit's details are fetched only when
//! it is focused, with one `GetAll` per interface, and stay cached.
//!
//! Changes arrive as [`Event`]s, to pass to [`Units::apply`]: from
//! [`subscription`], and from the futures [`Units::focus`], [`Units::poll`]
//! and [`Units::apply`] return. The subscription receives systemd's signals
//! for all loaded units; they update the list and every cached unit. What
//! systemd does not signal (resource usage) is polled for the focused unit
//! only, so a cached unit gets it re-read when it is focused again.

use futures::{FutureExt, StreamExt, future::BoxFuture};
use iced::{
	Color, Element, Subscription,
	futures::{SinkExt, channel::mpsc},
};
use jiff::{SignedDuration, Span, Timestamp};
use neo_widgets::style::COLORS;
use nix::time::{ClockId, clock_gettime};
use std::{
	collections::{BTreeMap, HashMap},
	fmt,
	num::NonZeroUsize,
	path::PathBuf,
	time::Duration,
};
use tokio::time::Instant;
use zbus_systemd::{
	systemd1::ManagerProxy,
	zbus::{
		self, MatchRule, Message as BusMessage, MessageStream, OwnedObjectPath, OwnedVariant,
		fdo::PropertiesProxy, message, names::InterfaceName, proxy::CacheProperties,
	},
};

use super::{Message, chip};

const DESTINATION: &str = "org.freedesktop.systemd1";
const MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";
const JOB_INTERFACE: &str = "org.freedesktop.systemd1.Job";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

/// How often [`Units::poll`] should run.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// The minimum time between re-reads of the unit list.
const RELIST_INTERVAL: Duration = Duration::from_millis(500);

/// Cgroup properties systemd never emits change signals for.
const RESOURCE_PROPERTIES: &[&str] = &[
	"TasksCurrent",
	"TasksMax",
	"MemoryCurrent",
	"MemoryPeak",
	"CPUUsageNSec",
];

#[derive(Debug, Clone)]
pub struct Units {
	scope: Scope,
	connection: zbus::Connection,
	listed_units: Vec<ListedUnit>,
	/// Every unit resolved so far. All are kept up to date from signals; only
	/// the focused one is polled.
	units: HashMap<String, Unit>,
	/// The focused unit's name; it may still be resolving.
	focused: Option<String>,
}

impl Units {
	pub async fn new(scope: Scope) -> Result<Self, zbus::Error> {
		let connection = scope.connect().await?;
		let manager = ManagerProxy::new(&connection).await?;
		let listed_units = list_units(&manager).await?;

		Ok(Self {
			scope,
			connection,
			listed_units,
			units: HashMap::new(),
			focused: None,
		})
	}

	#[must_use]
	pub fn scope(&self) -> Scope {
		self.scope
	}

	/// All loaded units, sorted by name.
	#[must_use]
	pub fn units(&self) -> &[ListedUnit] {
		&self.listed_units
	}

	#[must_use]
	pub fn num_units(&self) -> usize {
		self.listed_units.len()
	}

	/// Whether a unit of this name is loaded.
	#[must_use]
	pub fn is_listed(&self, name: &str) -> bool {
		self.index_of(name).is_some()
	}

	/// Where a loaded unit is in [`Self::units`].
	#[must_use]
	pub fn index_of(&self, name: &str) -> Option<usize> {
		self.listed_units
			.binary_search_by(|unit| unit.name.as_str().cmp(name))
			.ok()
	}

	/// A resolved unit's details.
	#[must_use]
	pub fn get_unit(&self, name: &str) -> Option<&Unit> {
		self.units.get(name)
	}

	/// The focused unit's name.
	#[must_use]
	pub fn focused_name(&self) -> Option<&str> {
		self.focused.as_deref()
	}

	/// The focused unit, once resolved.
	#[must_use]
	pub fn focused(&self) -> Option<&Unit> {
		self.units.get(self.focused.as_deref()?)
	}

	/// Focuses a unit, or none. The returned future resolves it, or, if it
	/// is cached, re-reads what systemd does not signal (see [`Self::poll`]).
	pub fn focus(&mut self, name: Option<&str>) -> Option<BoxFuture<'static, Event>> {
		self.focused = name.map(str::to_string);

		if self.focused().is_some() {
			self.poll()
		} else {
			self.fetch_focused()
		}
	}

	/// Re-reads the properties of the focused unit that systemd never
	/// signals: its relations, and per type, e.g. its resource use. Run every
	/// [`POLL_INTERVAL`].
	#[must_use]
	pub fn poll(&self) -> Option<BoxFuture<'static, Event>> {
		let unit = self.focused()?;
		let kind = unit
			.unit_type
			.interface()
			.map(|interface| (interface, unit.unit_type.polled_properties()))
			.filter(|(_, names)| !names.is_empty());
		let connection = self.connection.clone();
		let path = unit.path.clone();
		let scope = self.scope;

		Some(
			async move {
				let mut changes = Vec::new();
				let Ok(proxy) = properties(&connection, &path).await else {
					return Event { scope, changes };
				};

				// Relations are most of the Unit interface: one call for all.
				let relations = async {
					proxy
						.get_all(interface_name(UNIT_INTERFACE))
						.await
						.map(|mut properties| {
							properties.retain(|name, _| Relation::from_property(name).is_some());
							properties
						})
						.unwrap_or_default()
				};
				let kind_properties = async {
					let Some((interface, names)) = &kind else {
						return HashMap::new();
					};
					let values = futures::future::join_all(
						names
							.iter()
							.map(|name| proxy.get(interface_name(interface), name)),
					)
					.await;
					names
						.iter()
						.zip(values)
						.filter_map(|(name, value)| Some((name.to_string(), value.ok()?)))
						.collect::<HashMap<_, _>>()
				};
				let (relations, kind_properties) = futures::join!(relations, kind_properties);

				if !relations.is_empty() {
					changes.push(Change::Properties {
						path: path.clone(),
						interface: UNIT_INTERFACE.to_string(),
						properties: relations,
					});
				}
				if let Some((interface, _)) = kind
					&& !kind_properties.is_empty()
				{
					changes.push(Change::Properties {
						path,
						interface: interface.to_string(),
						properties: kind_properties,
					});
				}
				Event { scope, changes }
			}
			.boxed(),
		)
	}

	/// Applies an event; the returned future fetches what it made stale.
	pub fn apply(&mut self, event: Event) -> Option<BoxFuture<'static, Event>> {
		// From a previous scope's subscription or request.
		if event.scope != self.scope {
			return None;
		}

		let mut refetch = false;
		for change in event.changes {
			match change {
				Change::Properties {
					path,
					interface,
					properties,
				} => {
					if interface == UNIT_INTERFACE
						&& let Some(listed) = self.listed_units.iter_mut().find(|u| u.path == path)
					{
						for (name, value) in &properties {
							listed.apply(name, value);
						}
					}
					for unit in self.units.values_mut().filter(|u| u.path == path) {
						for (name, value) in &properties {
							unit.apply(&interface, name, value);
						}
					}
				}
				Change::Removed(path) => {
					if let Some(focused) = &self.focused
						&& self
							.listed_units
							.iter()
							.any(|u| u.path == path && u.name == *focused)
					{
						self.focused = None;
					}
					self.listed_units.retain(|u| u.path != path);
					self.units.retain(|_, u| u.path != path);
				}
				Change::JobNew { unit, job } => {
					if let Some(listed) = self.listed_units.iter_mut().find(|u| u.name == unit) {
						listed.job = Some(job);
					}
				}
				Change::JobRemoved { unit, id } => {
					if let Some(listed) = self.listed_units.iter_mut().find(|u| u.name == unit)
						&& listed.job.as_ref().is_some_and(|job| job.id == id)
					{
						listed.job = None;
					}
				}
				Change::Listed(units) => self.listed_units = units,
				Change::Resolved(unit) => {
					self.units.insert(unit.name.clone(), unit);
				}
				// Unsignalled configuration (unit file, dependencies, ...)
				// may be stale in every cached unit.
				Change::ConfigChanged => {
					let focused = self.focused.as_ref();
					self.units.retain(|key, _| Some(key) == focused);
					refetch = true;
				}
			}
		}

		if refetch { self.fetch_focused() } else { None }
	}

	/// Fully fetches the focused unit.
	fn fetch_focused(&self) -> Option<BoxFuture<'static, Event>> {
		let name = self.focused.clone()?;
		let path = self
			.listed_units
			.iter()
			.find(|unit| unit.name == name)
			.map(|unit| unit.path.clone());
		let connection = self.connection.clone();
		let scope = self.scope;

		Some(
			async move {
				let fetch = async {
					let path = match path {
						Some(path) => path,
						None => {
							ManagerProxy::new(&connection)
								.await?
								.get_unit(name.clone())
								.await?
						}
					};
					Unit::fetch(&connection, path, name).await
				};
				let changes = match fetch.await {
					Ok(unit) => vec![Change::Resolved(unit)],
					Err(e) => {
						log::warn!("Failed to resolve unit: {e}");
						Vec::new()
					}
				};
				Event { scope, changes }
			}
			.boxed(),
		)
	}
}

/// Changes to the units of a scope, for [`Units::apply`].
#[derive(Debug, Clone)]
pub struct Event {
	scope: Scope,
	changes: Vec<Change>,
}

#[derive(Debug, Clone)]
enum Change {
	/// Properties of the unit at `path` changed or were re-read.
	Properties {
		path: OwnedObjectPath,
		interface: String,
		properties: HashMap<String, OwnedVariant>,
	},
	/// A unit was unloaded.
	Removed(OwnedObjectPath),
	JobNew {
		unit: String,
		job: Job,
	},
	JobRemoved {
		unit: String,
		id: u32,
	},
	/// The unit list was re-read.
	Listed(Vec<ListedUnit>),
	/// A unit's details were fetched.
	Resolved(Unit),
	/// Unit files or the manager's configuration changed, so properties
	/// systemd does not signal may have changed too.
	ConfigChanged,
}

/// Systemd's signals for `scope`, as [`Event`]s.
pub fn subscription(scope: Scope) -> Subscription<Event> {
	Subscription::run_with(scope, |scope| {
		let scope = *scope;
		iced::stream::channel(64, async move |mut output: mpsc::Sender<Event>| {
			if let Err(e) = watch(scope, &mut output).await {
				log::error!("Watching systemd ({scope}) failed: {e}");
			}
		})
	})
}

async fn watch(scope: Scope, output: &mut mpsc::Sender<Event>) -> zbus::Result<()> {
	let connection = scope.connect().await?;

	let rule = MatchRule::builder()
		.msg_type(message::Type::Signal)
		.sender(DESTINATION)
		.build()?;
	let mut signals =
		MessageStream::for_match_rule(rule, &connection, NonZeroUsize::new(256)).await?;

	let manager = ManagerProxy::new(&connection).await?;
	// systemd only emits most signals once a client has subscribed; the
	// subscription ends with the connection.
	manager.subscribe().await?;

	let mut watcher = Watcher {
		connection,
		manager,
		last_relist: None,
		pending_relist: None,
	};
	// Covers changes between `Units::new` listing and subscribing.
	let mut changes = watcher.relist().await?;

	loop {
		if !changes.is_empty() {
			let event = Event {
				scope,
				changes: std::mem::take(&mut changes),
			};
			if output.send(event).await.is_err() {
				return Ok(());
			}
		}

		let pending = watcher.pending_relist;
		tokio::select! {
			msg = signals.next() => match msg {
				Some(Ok(msg)) => changes = watcher.signal(&msg).await,
				Some(Err(e)) => log::warn!("Bad systemd signal: {e}"),
				None => return Ok(()),
			},
			() = tokio::time::sleep_until(pending.unwrap_or_else(Instant::now)), if pending.is_some() => {
				changes = watcher.relist().await.unwrap_or_else(|e| {
					log::warn!("Failed to list units: {e}");
					Vec::new()
				});
			}
		}
	}
}

struct Watcher {
	connection: zbus::Connection,
	manager: ManagerProxy<'static>,
	last_relist: Option<Instant>,
	/// When a relist skipped by the rate limit is due.
	pending_relist: Option<Instant>,
}

impl Watcher {
	async fn signal(&mut self, msg: &BusMessage) -> Vec<Change> {
		match self.try_signal(msg).await {
			Ok(changes) => changes,
			Err(e) => {
				log::warn!("Failed to handle systemd signal: {e}");
				Vec::new()
			}
		}
	}

	async fn try_signal(&mut self, msg: &BusMessage) -> zbus::Result<Vec<Change>> {
		let header = msg.header();
		let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
			return Ok(Vec::new());
		};
		let body = msg.body();

		Ok(match (interface.as_str(), member.as_str()) {
			(PROPERTIES_INTERFACE, "PropertiesChanged") => {
				let Some(path) = header.path() else {
					return Ok(Vec::new());
				};
				// None of the properties used here are invalidated rather
				// than sent, so the invalidated list is ignored.
				let (interface, properties, _): (
					String,
					HashMap<String, OwnedVariant>,
					Vec<String>,
				) = body.deserialize()?;
				vec![Change::Properties {
					path: path.to_owned().into(),
					interface,
					properties,
				}]
			}
			// Not `ListUnitsByNames`: that loads the unit, and if it is
			// garbage-collected right away, that is another `UnitNew`.
			(MANAGER_INTERFACE, "UnitNew") => {
				let due = self
					.last_relist
					.is_none_or(|last| last.elapsed() >= RELIST_INTERVAL);
				if due {
					self.relist().await?
				} else {
					if self.pending_relist.is_none() {
						self.pending_relist = self.last_relist.map(|last| last + RELIST_INTERVAL);
					}
					Vec::new()
				}
			}
			(MANAGER_INTERFACE, "UnitRemoved") => {
				let (_, path): (String, OwnedObjectPath) = body.deserialize()?;
				vec![Change::Removed(path)]
			}
			(MANAGER_INTERFACE, "JobNew") => {
				let (id, path, unit): (u32, OwnedObjectPath, String) = body.deserialize()?;
				// The job may already be gone; it is then about to be removed.
				let Ok(kind) = properties(&self.connection, &path)
					.await?
					.get(interface_name(JOB_INTERFACE), "JobType")
					.await
				else {
					return Ok(Vec::new());
				};
				vec![Change::JobNew {
					unit,
					job: Job {
						id,
						kind: String::try_from(kind).unwrap_or_default(),
						path,
					},
				}]
			}
			(MANAGER_INTERFACE, "JobRemoved") => {
				let (id, _, unit, _): (u32, OwnedObjectPath, String, String) =
					body.deserialize()?;
				vec![Change::JobRemoved { unit, id }]
			}
			(MANAGER_INTERFACE, "Reloading") => {
				let (starting,): (bool,) = body.deserialize()?;
				if starting {
					return Ok(Vec::new());
				}
				let mut changes = self.relist().await?;
				changes.push(Change::ConfigChanged);
				changes
			}
			(MANAGER_INTERFACE, "UnitFilesChanged") => vec![Change::ConfigChanged],
			_ => Vec::new(),
		})
	}

	async fn relist(&mut self) -> zbus::Result<Vec<Change>> {
		self.pending_relist = None;
		self.last_relist = Some(Instant::now());
		Ok(vec![Change::Listed(list_units(&self.manager).await?)])
	}
}

async fn list_units(manager: &ManagerProxy<'_>) -> zbus::Result<Vec<ListedUnit>> {
	let mut units: Vec<ListedUnit> = manager
		.list_units()
		.await?
		.into_iter()
		.map(ListedUnit::from)
		.collect();
	units.sort_by(|a, b| a.name.cmp(&b.name));
	Ok(units)
}

async fn properties(
	conn: &zbus::Connection, path: &OwnedObjectPath,
) -> zbus::Result<PropertiesProxy<'static>> {
	PropertiesProxy::builder(conn)
		.destination(DESTINATION)
		.path(path.clone())
		.cache_properties(CacheProperties::No)
		.build()
		.await
}

fn interface_name(name: &'static str) -> InterfaceName<'static> {
	InterfaceName::from_static_str_unchecked(name)
}

/// Converts a property value, `None` if it has another type.
fn prop<T: TryFrom<OwnedVariant>>(value: &OwnedVariant) -> Option<T> {
	T::try_from(value.try_clone().ok()?).ok()
}

/// Assigns a property value if it has the expected type.
fn set<T: TryFrom<OwnedVariant>>(field: &mut T, value: &OwnedVariant) {
	if let Some(value) = prop(value) {
		*field = value;
	}
}

#[derive(Debug, Clone)]
pub struct Unit {
	pub name: String,
	pub path: OwnedObjectPath,
	pub unit_type: UnitType,
	pub state: ActiveState,
	pub sub_state: String,
	/// The unit's name if it has none.
	pub description: String,
	active_enter: Option<Timestamp>,
	/// When the state last changed, sub-state included.
	state_change: Option<Timestamp>,
	pub start_on_login: bool,
	pub unit_file: Option<PathBuf>,
	/// Other units by how they relate to this one, each sorted by name.
	relations: BTreeMap<Relation, Vec<String>>,
	pub kind: UnitKind,
}

impl Unit {
	/// Fetches all of a unit's properties: one `GetAll` per interface.
	async fn fetch(
		conn: &zbus::Connection, path: OwnedObjectPath, name: String,
	) -> Result<Self, zbus::Error> {
		let unit_type = UnitType::from_name(&name)
			.ok_or_else(|| zbus::Error::Failure(format!("unit {name:?} has an unknown type")))?;
		let proxy = properties(conn, &path).await?;

		let kind_properties = async {
			match unit_type.interface() {
				Some(interface) => proxy.get_all(interface_name(interface)).await,
				None => Ok(HashMap::new()),
			}
		};
		let (unit_properties, kind_properties) = futures::try_join!(
			proxy.get_all(interface_name(UNIT_INTERFACE)),
			kind_properties,
		)?;

		let mut unit = Self {
			name,
			path,
			unit_type,
			state: ActiveState::Inactive,
			sub_state: String::new(),
			description: String::new(),
			active_enter: None,
			state_change: None,
			start_on_login: false,
			unit_file: None,
			relations: BTreeMap::new(),
			kind: UnitKind::empty(unit_type),
		};
		for (name, value) in &unit_properties {
			unit.apply(UNIT_INTERFACE, name, value);
		}
		if let Some(interface) = unit_type.interface() {
			for (name, value) in &kind_properties {
				unit.apply(interface, name, value);
			}
		}
		Ok(unit)
	}

	/// When the unit last became active, if it still is.
	#[must_use]
	pub fn active_since(&self) -> Option<Timestamp> {
		matches!(self.state, ActiveState::Active | ActiveState::Reloading)
			.then_some(self.active_enter)
			.flatten()
	}

	/// Whether an automount's file system is mounted, and since when. `None`
	/// for other units, or an automount that isn't active.
	#[must_use]
	pub fn automount_state(&self) -> Option<AutomountState> {
		if !matches!(self.kind, UnitKind::Automount(_)) || self.active_since().is_none() {
			return None;
		}
		// `waiting` while only the autofs trap is set up, `running` while
		// mounted; the switch between them is a state change.
		Some(match self.sub_state.as_str() {
			"running" => AutomountState::Mounted(self.state_change),
			// Still waiting since it was started.
			_ if self.state_change == self.active_enter => AutomountState::NeverMounted,
			_ => AutomountState::Unmounted(self.state_change),
		})
	}

	/// The units related to this one by `relation`, sorted by name.
	#[must_use]
	pub fn related(&self, relation: Relation) -> &[String] {
		self.relations.get(&relation).map_or(&[], Vec::as_slice)
	}

	/// Every relation this unit has to others, in [`Relation`] order.
	pub fn relations(&self) -> impl Iterator<Item = (Relation, &[String])> {
		self.relations
			.iter()
			.filter(|(_, names)| !names.is_empty())
			.map(|(&relation, names)| (relation, names.as_slice()))
	}

	fn set_related(&mut self, relation: Relation, mut names: Vec<String>) {
		names.retain(|name| !name.is_empty());
		names.sort_unstable();
		self.relations.insert(relation, names);
	}

	fn apply(&mut self, interface: &str, name: &str, value: &OwnedVariant) {
		if interface != UNIT_INTERFACE {
			// The kinds of unit that can be in a slice each have this.
			if name == "Slice" {
				if let Some(slice) = prop::<String>(value) {
					self.set_related(Relation::Slice, vec![slice]);
				}
				return;
			}
			if Some(interface) == self.unit_type.interface() {
				self.kind.apply(name, value);
			}
			return;
		}

		match name {
			"ActiveState" => {
				if let Some(state) = prop::<String>(value) {
					self.state = ActiveState::from(state);
				}
			}
			"SubState" => set(&mut self.sub_state, value),
			"Description" => set(&mut self.description, value),
			"ActiveEnterTimestamp" => {
				self.active_enter = prop(value).and_then(usec_timestamp);
			}
			"StateChangeTimestamp" => {
				self.state_change = prop(value).and_then(usec_timestamp);
			}
			"UnitFileState" => {
				if let Some(state) = prop::<String>(value) {
					self.start_on_login = matches!(state.as_str(), "enabled" | "enabled-runtime");
				}
			}
			"FragmentPath" => {
				if let Some(path) = prop::<String>(value) {
					self.unit_file = (!path.is_empty()).then(|| PathBuf::from(path));
				}
			}
			_ => {
				if let Some(relation) = Relation::from_property(name)
					&& let Some(names) = prop::<Vec<String>>(value)
				{
					self.set_related(relation, names);
				}
			}
		}
	}
}

/// How another unit relates to a unit: a systemd dependency, by the name of
/// its property. Ordering dependencies (`Before`/`After`) are left out, as
/// they're mostly noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
	/// The slice the unit is in.
	Slice,
	/// The units in a slice.
	SliceOf,
	Requires,
	Requisite,
	BindsTo,
	Wants,
	Upholds,
	PartOf,
	RequiredBy,
	RequisiteOf,
	BoundBy,
	WantedBy,
	UpheldBy,
	ConsistsOf,
	Triggers,
	TriggeredBy,
	OnFailure,
	OnFailureOf,
	OnSuccess,
	OnSuccessOf,
	Conflicts,
	ConflictedBy,
}

impl Relation {
	/// The relations listed on the Unit interface (all but [`Self::Slice`]).
	const PROPERTIES: &[(&str, Self)] = &[
		("SliceOf", Self::SliceOf),
		("Requires", Self::Requires),
		("Requisite", Self::Requisite),
		("BindsTo", Self::BindsTo),
		("Wants", Self::Wants),
		("Upholds", Self::Upholds),
		("PartOf", Self::PartOf),
		("RequiredBy", Self::RequiredBy),
		("RequisiteOf", Self::RequisiteOf),
		("BoundBy", Self::BoundBy),
		("WantedBy", Self::WantedBy),
		("UpheldBy", Self::UpheldBy),
		("ConsistsOf", Self::ConsistsOf),
		("Triggers", Self::Triggers),
		("TriggeredBy", Self::TriggeredBy),
		("OnFailure", Self::OnFailure),
		("OnFailureOf", Self::OnFailureOf),
		("OnSuccess", Self::OnSuccess),
		("OnSuccessOf", Self::OnSuccessOf),
		("Conflicts", Self::Conflicts),
		("ConflictedBy", Self::ConflictedBy),
	];

	fn from_property(name: &str) -> Option<Self> {
		Self::PROPERTIES
			.iter()
			.find(|(property, _)| *property == name)
			.map(|&(_, relation)| relation)
	}

	#[must_use]
	pub fn label(self) -> &'static str {
		match self {
			Self::Slice => "Slice",
			Self::SliceOf => "Units in slice",
			Self::Requires => "Requires",
			Self::Requisite => "Requisite",
			Self::BindsTo => "Binds to",
			Self::Wants => "Wants",
			Self::Upholds => "Upholds",
			Self::PartOf => "Part of",
			Self::RequiredBy => "Required by",
			Self::RequisiteOf => "Requisite of",
			Self::BoundBy => "Bound by",
			Self::WantedBy => "Wanted by",
			Self::UpheldBy => "Upheld by",
			Self::ConsistsOf => "Consists of",
			Self::Triggers => "Triggers",
			Self::TriggeredBy => "Triggered by",
			Self::OnFailure => "On failure",
			Self::OnFailureOf => "On failure of",
			Self::OnSuccess => "On success",
			Self::OnSuccessOf => "On success of",
			Self::Conflicts => "Conflicts with",
			Self::ConflictedBy => "Conflicted by",
		}
	}
}

#[derive(Debug, Clone)]
pub enum UnitKind {
	Service(Service),
	Socket(Socket),
	Timer(Timer),
	Path(PathUnit),
	Mount(Mount),
	Automount(Automount),
	Swap(Swap),
	Slice(Slice),
	Scope(ResourceScope),
	Device(Device),
	Target,
}

impl UnitKind {
	fn empty(unit_type: UnitType) -> Self {
		match unit_type {
			UnitType::Service => Self::Service(Service::default()),
			UnitType::Socket => Self::Socket(Socket::default()),
			UnitType::Timer => Self::Timer(Timer::default()),
			UnitType::Path => Self::Path(PathUnit::default()),
			UnitType::Mount => Self::Mount(Mount::default()),
			UnitType::Automount => Self::Automount(Automount::default()),
			UnitType::Swap => Self::Swap(Swap::default()),
			UnitType::Slice => Self::Slice(Slice::default()),
			UnitType::Scope => Self::Scope(ResourceScope::default()),
			UnitType::Device => Self::Device(Device::default()),
			UnitType::Target => Self::Target,
		}
	}

	/// Applies a property of the type-specific interface.
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match self {
			Self::Service(service) => service.apply(name, value),
			Self::Socket(socket) => socket.apply(name, value),
			Self::Timer(timer) => timer.apply(name, value),
			Self::Path(path) => path.apply(name, value),
			Self::Mount(mount) => mount.apply(name, value),
			Self::Automount(automount) => automount.apply(name, value),
			Self::Swap(swap) => swap.apply(name, value),
			Self::Slice(slice) => slice.resources.apply(name, value),
			Self::Scope(scope) => scope.apply(name, value),
			Self::Device(device) => device.apply(name, value),
			Self::Target => {}
		}
	}
}

/// Only for unit types that have a cgroup.
/// `None` means not available, or no limit for `task_limit`.
#[derive(Debug, Clone, Default)]
pub struct Resources {
	pub tasks: Option<u64>,
	pub task_limit: Option<u64>,
	pub memory: Option<u64>,
	pub memory_peak: Option<u64>,
	pub cpu_time: Option<jiff::Span>,
}

impl Resources {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		let field = match name {
			"TasksCurrent" => &mut self.tasks,
			"TasksMax" => &mut self.task_limit,
			"MemoryCurrent" => &mut self.memory,
			"MemoryPeak" => &mut self.memory_peak,
			"CPUUsageNSec" => {
				if let Some(ns) = prop::<u64>(value) {
					self.cpu_time = available(ns)
						.and_then(|ns| i64::try_from(ns).ok())
						.map(|ns| jiff::Span::new().nanoseconds(ns));
				}
				return;
			}
			_ => return,
		};
		if let Some(v) = prop::<u64>(value) {
			*field = available(v);
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Service {
	pub main_process: Option<MainProcess>,
	pub restart: Restart,
	pub resources: Resources,
}

impl Service {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"MainPID" => {
				if let Some(pid) = prop::<u32>(value) {
					self.main_process = MainProcess::new(pid);
				}
			}
			"Restart" => {
				if let Some(restart) = prop::<String>(value) {
					self.restart = Restart::from(restart);
				}
			}
			_ => self.resources.apply(name, value),
		}
	}
}

#[derive(Debug, Clone)]
pub struct MainProcess {
	pub pid: u32,
	pub name: String,
}

impl MainProcess {
	fn new(pid: u32) -> Option<Self> {
		if pid == 0 {
			return None;
		}
		let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
		Some(Self {
			pid,
			name: comm.trim_end().to_string(),
		})
	}
}

#[derive(Debug, Clone, Default)]
pub enum Restart {
	#[default]
	No,
	Always,
	OnSuccess,
	OnFailure,
	OnAbnormal,
	OnAbort,
	OnWatchdog,
	Unknown(String),
}

impl fmt::Display for Restart {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Restart::No => write!(f, "no"),
			Restart::Always => write!(f, "always"),
			Restart::OnSuccess => write!(f, "on-success"),
			Restart::OnFailure => write!(f, "on-failure"),
			Restart::OnAbnormal => write!(f, "on-abnormal"),
			Restart::OnAbort => write!(f, "on-abort"),
			Restart::OnWatchdog => write!(f, "on-watchdog"),
			Restart::Unknown(other) => write!(f, "unknown ({other})"),
		}
	}
}

impl From<String> for Restart {
	fn from(value: String) -> Self {
		match value.as_str() {
			"no" => Self::No,
			"always" => Self::Always,
			"on-success" => Self::OnSuccess,
			"on-failure" => Self::OnFailure,
			"on-abnormal" => Self::OnAbnormal,
			"on-abort" => Self::OnAbort,
			"on-watchdog" => Self::OnWatchdog,
			_ => Self::Unknown(value),
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Socket {
	pub listen: Vec<Listen>,
	pub accept: bool,
	pub connections: u32,
	pub accepted: u32,
	pub resources: Resources,
}

impl Socket {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"Listen" => {
				if let Some(listen) = prop::<Vec<(String, String)>>(value) {
					self.listen = listen
						.into_iter()
						.map(|(kind, address)| Listen { kind, address })
						.collect();
				}
			}
			"Accept" => set(&mut self.accept, value),
			"NConnections" => set(&mut self.connections, value),
			"NAccepted" => set(&mut self.accepted, value),
			_ => self.resources.apply(name, value),
		}
	}
}

#[derive(Debug, Clone)]
pub struct Listen {
	/// "Stream", "Datagram", "FIFO", ...
	pub kind: String,
	pub address: String,
}

#[derive(Debug, Clone, Default)]
pub struct Timer {
	next_realtime: Option<Timestamp>,
	next_monotonic: Option<Timestamp>,
	pub last: Option<Timestamp>,
	pub persistent: bool,
}

impl Timer {
	/// Like `systemctl list-timers`: the earlier of the calendar and the
	/// monotonic elapse.
	#[must_use]
	pub fn next(&self) -> Option<Timestamp> {
		match (self.next_realtime, self.next_monotonic) {
			(Some(a), Some(b)) => Some(a.min(b)),
			(a, b) => a.or(b),
		}
	}

	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"NextElapseUSecRealtime" => self.next_realtime = prop(value).and_then(usec_timestamp),
			"NextElapseUSecMonotonic" => {
				self.next_monotonic = prop(value).and_then(monotonic_usec_timestamp);
			}
			"LastTriggerUSec" => self.last = prop(value).and_then(usec_timestamp),
			"Persistent" => set(&mut self.persistent, value),
			_ => {}
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct PathUnit {
	pub watches: Vec<Watch>,
}

impl PathUnit {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"Paths" => {
				if let Some(paths) = prop::<Vec<(String, String)>>(value) {
					self.watches = paths
						.into_iter()
						.map(|(condition, path)| Watch {
							condition,
							path: PathBuf::from(path),
						})
						.collect();
				}
			}
			_ => {}
		}
	}
}

#[derive(Debug, Clone)]
pub struct Watch {
	/// "PathExists", "PathChanged", "PathModified", ...
	pub condition: String,
	pub path: PathBuf,
}

impl Watch {
	/// When the path triggers, as a label for it: "When changed".
	#[must_use]
	pub fn when(&self) -> &str {
		match self.condition.as_str() {
			"PathExists" => "When exists",
			"PathExistsGlob" => "When matched",
			"PathChanged" => "When changed",
			"PathModified" => "When modified",
			"DirectoryNotEmpty" => "When not empty",
			other => other,
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Mount {
	pub what: String,
	pub mount_point: PathBuf,
	pub fs_type: String,
	pub options: String,
	pub resources: Resources,
}

impl Mount {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"What" => set(&mut self.what, value),
			"Where" => {
				if let Some(path) = prop::<String>(value) {
					self.mount_point = PathBuf::from(path);
				}
			}
			"Type" => set(&mut self.fs_type, value),
			"Options" => set(&mut self.options, value),
			_ => self.resources.apply(name, value),
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Automount {
	pub mount_point: PathBuf,
	/// `None` if it never unmounts for being idle.
	pub idle_timeout: Option<Span>,
}

impl Automount {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"Where" => {
				if let Some(path) = prop::<String>(value) {
					self.mount_point = PathBuf::from(path);
				}
			}
			"TimeoutIdleUSec" => {
				if let Some(usec) = prop::<u64>(value) {
					self.idle_timeout = (usec != 0)
						.then(|| i64::try_from(usec).ok())
						.flatten()
						.map(|usec| Span::new().microseconds(usec));
				}
			}
			_ => {}
		}
	}
}

/// See [`Unit::automount_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomountState {
	/// Not mounted since the automount started.
	NeverMounted,
	/// Mounted, since then.
	Mounted(Option<Timestamp>),
	/// Unmounted, for being idle or by hand, at that time.
	Unmounted(Option<Timestamp>),
}

#[derive(Debug, Clone, Default)]
pub struct Swap {
	pub what: PathBuf,
	pub priority: i32,
	pub resources: Resources,
}

impl Swap {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"What" => {
				if let Some(what) = prop::<String>(value) {
					self.what = PathBuf::from(what);
				}
			}
			"Priority" => set(&mut self.priority, value),
			_ => self.resources.apply(name, value),
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Slice {
	pub resources: Resources,
}

#[derive(Debug, Clone, Default)]
pub struct ResourceScope {
	pub controller: Option<String>,
	pub resources: Resources,
}

impl ResourceScope {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"Controller" => {
				if let Some(controller) = prop::<String>(value) {
					self.controller = (!controller.is_empty()).then_some(controller);
				}
			}
			_ => self.resources.apply(name, value),
		}
	}
}

#[derive(Debug, Clone, Default)]
pub struct Device {
	pub sysfs_path: Option<PathBuf>,
}

impl Device {
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		if name == "SysFSPath"
			&& let Some(path) = prop::<String>(value)
		{
			self.sysfs_path = (!path.is_empty()).then(|| PathBuf::from(path));
		}
	}
}

#[derive(Debug, Clone)]
pub enum ActiveState {
	Active,
	Inactive,
	Failed,
	Activating,
	Deactivating,
	Maintenance,
	Reloading,
	Refreshing,
	Other(String),
}

impl From<String> for ActiveState {
	fn from(value: String) -> Self {
		match value.as_str() {
			"active" => Self::Active,
			"inactive" => Self::Inactive,
			"failed" => Self::Failed,
			"activating" => Self::Activating,
			"deactivating" => Self::Deactivating,
			"maintenance" => Self::Maintenance,
			"reloading" => Self::Reloading,
			"refreshing" => Self::Refreshing,
			_ => Self::Other(value),
		}
	}
}

impl ActiveState {
	fn is_failure(&self) -> bool {
		matches!(self, Self::Failed)
	}

	pub fn view<'a>(&'a self, sub_state: &'a str) -> Element<'a, Message> {
		let text = match self {
			Self::Inactive => sub_state,
			_ => self.text(),
		};

		chip(text, self.color(sub_state))
	}

	pub fn view_with_substate<'a>(&'a self, sub_state: &'a str) -> Element<'a, Message> {
		chip(
			format!("{} ({})", self.text(), sub_state),
			self.color(sub_state),
		)
	}

	fn color(&self, sub_state: &str) -> Color {
		match self {
			Self::Active => COLORS.feedback.success,
			Self::Inactive if sub_state == "dead" => COLORS.feedback.info,
			Self::Inactive => COLORS.separator,
			Self::Failed => COLORS.feedback.danger,
			Self::Activating => COLORS.feedback.success90,
			Self::Deactivating => COLORS.feedback.info90,
			Self::Reloading | Self::Refreshing => COLORS.feedback.warning90,
			_ => COLORS.white,
		}
	}

	fn text<'a>(&'a self) -> &'a str {
		match self {
			ActiveState::Active => "active",
			ActiveState::Inactive => "inactive",
			ActiveState::Failed => "failed",
			ActiveState::Activating => "activating",
			ActiveState::Deactivating => "deactivating",
			ActiveState::Maintenance => "maintenance",
			ActiveState::Reloading => "reloading",
			ActiveState::Refreshing => "refreshing",
			ActiveState::Other(other) => &*other,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
	System,
	User,
}

impl fmt::Display for Scope {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::System => write!(f, "System"),
			Self::User => write!(f, "User"),
		}
	}
}

impl Scope {
	async fn connect(&self) -> zbus::Result<zbus::Connection> {
		match self {
			Self::System => zbus::Connection::system().await,
			Self::User => zbus::Connection::session().await,
		}
	}
}

#[derive(Debug, Clone)]
pub struct ListedUnit {
	pub name: String,
	pub description: String,
	pub load_state: String,
	pub active_state: ActiveState,
	pub sub_state: String,
	/// Unit whose state this one follows, mostly for devices
	pub following: Option<String>,
	pub path: OwnedObjectPath,
	pub job: Option<Job>,
}

impl ListedUnit {
	/// Applies a property of the `Unit` interface.
	fn apply(&mut self, name: &str, value: &OwnedVariant) {
		match name {
			"Description" => set(&mut self.description, value),
			"LoadState" => set(&mut self.load_state, value),
			"ActiveState" => {
				if let Some(state) = prop::<String>(value) {
					self.active_state = ActiveState::from(state);
				}
			}
			"SubState" => set(&mut self.sub_state, value),
			_ => {}
		}
	}
}

/// A queued or running start/stop/restart
#[derive(Debug, Clone)]
pub struct Job {
	pub id: u32,
	pub kind: String,
	pub path: OwnedObjectPath,
}

pub type RawListedUnit = (
	String,          // name
	String,          // description
	String,          // load state
	String,          // active state
	String,          // sub state
	String,          // following, "" if none
	OwnedObjectPath, // unit path
	u32,             // job id, 0 if none
	String,          // job type
	OwnedObjectPath, // job path
);

impl From<RawListedUnit> for ListedUnit {
	fn from(
		(
			name,
			description,
			load_state,
			active_state,
			sub_state,
			following,
			path,
			job_id,
			job_kind,
			job_path,
		): RawListedUnit,
	) -> Self {
		Self {
			name,
			description,
			load_state,
			active_state: ActiveState::from(active_state),
			sub_state,
			following: (!following.is_empty()).then_some(following),
			path,
			job: (job_id != 0).then_some(Job {
				id: job_id,
				kind: job_kind,
				path: job_path,
			}),
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnitType {
	Service,
	Socket,
	Timer,
	Path,
	Mount,
	Automount,
	Swap,
	Slice,
	Scope,
	Device,
	Target,
}

impl UnitType {
	pub fn from_name(name: &str) -> Option<Self> {
		let (_, suffix) = name.rsplit_once('.')?;
		Some(match suffix {
			"service" => Self::Service,
			"socket" => Self::Socket,
			"timer" => Self::Timer,
			"path" => Self::Path,
			"mount" => Self::Mount,
			"automount" => Self::Automount,
			"swap" => Self::Swap,
			"slice" => Self::Slice,
			"scope" => Self::Scope,
			"device" => Self::Device,
			"target" => Self::Target,
			_ => return None,
		})
	}

	/// The type-specific D-Bus interface, if it has any properties.
	fn interface(self) -> Option<&'static str> {
		Some(match self {
			Self::Service => "org.freedesktop.systemd1.Service",
			Self::Socket => "org.freedesktop.systemd1.Socket",
			Self::Timer => "org.freedesktop.systemd1.Timer",
			Self::Path => "org.freedesktop.systemd1.Path",
			Self::Mount => "org.freedesktop.systemd1.Mount",
			Self::Automount => "org.freedesktop.systemd1.Automount",
			Self::Swap => "org.freedesktop.systemd1.Swap",
			Self::Slice => "org.freedesktop.systemd1.Slice",
			Self::Scope => "org.freedesktop.systemd1.Scope",
			Self::Device => "org.freedesktop.systemd1.Device",
			Self::Target => return None,
		})
	}

	/// Type-specific properties systemd never signals changes of.
	fn polled_properties(self) -> Vec<&'static str> {
		match self {
			Self::Socket => [RESOURCE_PROPERTIES, &["NConnections", "NAccepted"]].concat(),
			Self::Service | Self::Mount | Self::Swap | Self::Slice | Self::Scope => {
				RESOURCE_PROPERTIES.to_vec()
			}
			_ => Vec::new(),
		}
	}
}

fn available(v: u64) -> Option<u64> {
	(v != u64::MAX).then_some(v)
}

/// A realtime systemd `usec_t`; 0 and `u64::MAX` mean unset.
fn usec_timestamp(usec: u64) -> Option<Timestamp> {
	if usec == 0 {
		return None;
	}
	Timestamp::from_microsecond(i64::try_from(available(usec)?).ok()?).ok()
}

/// A `CLOCK_MONOTONIC` systemd `usec_t`, converted to wall-clock time.
fn monotonic_usec_timestamp(usec: u64) -> Option<Timestamp> {
	if usec == 0 {
		return None;
	}
	let usec = i64::try_from(available(usec)?).ok()?;
	let now = clock_gettime(ClockId::CLOCK_MONOTONIC).ok()?;
	let now_usec = now.tv_sec() * 1_000_000 + now.tv_nsec() / 1_000;
	Timestamp::now()
		.checked_add(SignedDuration::from_micros(usec - now_usec))
		.ok()
}
