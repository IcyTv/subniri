use std::cmp::Ordering;

use float_ord::FloatOrd;
use human_bytes::human_bytes;
use iced::{Alignment, Element, widget::text};
use neo_widgets::widgets::{ColumnWidths, TableColumn};
use strum::VariantArray;

use super::{Message, usage::Usage, widgets};
use crate::{
	processes::{Fields, Process},
	system::System,
};

#[derive(VariantArray, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
	Name,
	Pid,
	Cpu,
	Memory,
	Disk,
	Network,
	User,
}

impl TableColumn for Column {
	const ALL: &'static [Self] = Self::VARIANTS;

	fn title(self) -> &'static str {
		match self {
			Self::Name => "NAME",
			Self::Pid => "PID",
			Self::Cpu => "CPU",
			Self::Memory => "MEMORY",
			Self::Disk => "DISK",
			Self::Network => "NETWORK",
			Self::User => "USER",
		}
	}

	/// Width before the user resizes the column, in pixels.
	fn default_width(self) -> f32 {
		match self {
			Self::Name => 320.0,
			Self::Pid | Self::User => 90.0,
			_ => 110.0,
		}
	}

	/// The narrowest the column can be resized to: room for its title and
	/// the arrow that marks it as sorted.
	fn min_width(self) -> f32 {
		match self {
			Self::Name => 140.0,
			Self::Network => 100.0,
			Self::Memory => 96.0,
			_ => 64.0,
		}
	}

	/// Horizontal alignment of the column's header and cells.
	fn alignment(self) -> Alignment {
		match self {
			Self::Name => Alignment::Start,
			_ => Alignment::End,
		}
	}
}

impl Column {
	/// System-wide totals shown under the title.
	pub fn subtitle(self, system: &System) -> Option<String> {
		// TODO: placeholders.
		match self {
			Self::Cpu => Some(format!("{:.0}%", system.cpu.total)),
			Self::Memory => {
				let mem = system.memory.percentages().used;
				Some(format!("{:.0}%", mem * 100.0))
			}
			Self::Disk => {
				let rw: f64 = system
					.disks
					.iter()
					.map(|d| d.read_bytes_per_sec + d.write_bytes_per_sec)
					.sum();
				Some(format!("{} / s", human_bytes(rw)))
			}
			Self::Network => {
				let nw: f64 = system
					.networks
					.interfaces()
					.iter()
					.map(|n| n.download + n.upload)
					.sum();
				Some(format!("{} / s", human_bytes(nw)))
			}
			Self::Name | Self::Pid | Self::User => None,
		}
	}

	/// Whether the column shows usage, which is summed over subtrees.
	pub fn is_usage(self) -> bool {
		self.compare_usage(&Usage::default(), &Usage::default())
			.is_some()
	}

	/// Ascending by the column's value alone; usage columns compare `a_usage`
	/// and `b_usage`, which may be subtree totals.
	fn compare_key(self, a: &Process, a_usage: &Usage, b: &Process, b_usage: &Usage) -> Ordering {
		self.compare_usage(a_usage, b_usage)
			.unwrap_or_else(|| match self {
				Self::Name => a.name.cmp(&b.name),
				Self::User => a.user.cmp(&b.user),
				_ => a.pid.cmp(&b.pid),
			})
	}

	/// Ascending, for usage columns; `None` for the others.
	fn compare_usage(self, a: &Usage, b: &Usage) -> Option<Ordering> {
		Some(match self {
			Self::Cpu => FloatOrd(a.cpu).cmp(&FloatOrd(b.cpu)),
			Self::Memory => a.memory_bytes.cmp(&b.memory_bytes),
			Self::Disk => FloatOrd(a.disk_bytes).cmp(&FloatOrd(b.disk_bytes)),
			Self::Network => FloatOrd(a.network).cmp(&FloatOrd(b.network)),
			Self::Name | Self::Pid | Self::User => return None,
		})
	}

	/// The fields [`Self::compare`] reads, besides the pid.
	pub fn sort_fields(self) -> Fields {
		match self {
			Self::Name => Fields::NAME,
			Self::Pid => Fields::NONE,
			Self::Cpu => Fields::CPU,
			Self::Memory => Fields::MEMORY,
			Self::Disk => Fields::DISK,
			Self::Network => Fields::NETWORK,
			Self::User => Fields::USER,
		}
	}

	/// `process`'s cell, showing `usage` (its own, or its subtree's) in the
	/// usage columns.
	pub fn cell<'a>(
		self, process: &'a Process, usage: &Usage, memory_total: u64, net_available: bool,
	) -> Element<'a, Message> {
		self.usage_cell(usage, memory_total, net_available)
			.unwrap_or_else(|| match self {
				Self::Name => widgets::name(&process.name),
				Self::User => text(process.user).into(),
				_ => text(process.pid).into(),
			})
	}

	/// The cell for `usage` in usage columns; `None` for the others.
	pub fn usage_cell<'a>(
		self, usage: &Usage, memory_total: u64, net_available: bool,
	) -> Option<Element<'a, Message>> {
		Some(match self {
			Self::Cpu => widgets::cpu(usage.cpu),
			Self::Memory => widgets::memory(memory_total, usage.memory_bytes),
			Self::Disk => text(per_second(usage.disk_bytes)).into(),
			Self::Network if net_available => text(per_second(usage.network)).into(),
			Self::Network => text("-").into(),
			Self::Name | Self::Pid | Self::User => return None,
		})
	}
}

/// Each column's width, as set by the user.
pub type Widths = ColumnWidths<Column>;

/// The column the table is sorted by, and which way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
	pub column: Column,
	pub descending: bool,
}

impl Sort {
	/// `column` in its usual direction: usage columns the heaviest first, the
	/// others ascending.
	pub fn new(column: Column) -> Self {
		Self {
			column,
			descending: column.is_usage(),
		}
	}

	/// The sort after clicking `column`'s header: the other direction if it
	/// is already sorted by, otherwise its usual one.
	pub fn clicked(self, column: Column) -> Self {
		if column == self.column {
			Self {
				descending: !self.descending,
				..self
			}
		} else {
			Self::new(column)
		}
	}

	/// A total order (ties broken by ascending pid), as required for
	/// binary-search inserts.
	pub fn compare(self, a: &Process, b: &Process) -> Ordering {
		self.compare_with(a, &Usage::of(a), b, &Usage::of(b))
	}

	/// Like [`Self::compare`], but usage columns compare `a_usage` and
	/// `b_usage`, such as subtree totals, instead of the processes' own.
	pub fn compare_with(
		self, a: &Process, a_usage: &Usage, b: &Process, b_usage: &Usage,
	) -> Ordering {
		self.directed(self.column.compare_key(a, a_usage, b, b_usage))
			.then(a.pid.cmp(&b.pid))
	}

	/// Compares by usage, for usage columns; `None` for the others. Not a
	/// total order: ties are left equal.
	pub fn compare_usage(self, a: &Usage, b: &Usage) -> Option<Ordering> {
		self.column
			.compare_usage(a, b)
			.map(|ordering| self.directed(ordering))
	}

	/// Applies the direction to an ascending `ordering`.
	pub fn directed(self, ordering: Ordering) -> Ordering {
		if self.descending {
			ordering.reverse()
		} else {
			ordering
		}
	}
}

fn per_second(bytes: f64) -> String {
	format!("{}/s", human_bytes(bytes))
}

// For the planned status column.
#[expect(dead_code, reason = "the status column is not shown yet")]
mod status {
	use std::cmp::Ordering;

	use procfs::process::ProcState;

	/// Running processes first, unknown states last.
	pub fn compare(a: Option<ProcState>, b: Option<ProcState>) -> Ordering {
		rank(a).cmp(&rank(b))
	}

	fn rank(state: Option<ProcState>) -> usize {
		use ProcState::*;
		const ORDER: [ProcState; 11] = [
			Running, Sleeping, Waiting, Zombie, Stopped, Tracing, Dead, Wakekill, Waking, Parked,
			Idle,
		];
		state
			.and_then(|state| ORDER.iter().position(|&s| s == state))
			.unwrap_or(ORDER.len())
	}

	pub fn name(state: Option<ProcState>) -> &'static str {
		match state {
			Some(ProcState::Running) => "Running",
			Some(ProcState::Sleeping) => "Sleeping",
			Some(ProcState::Waiting) => "Waiting",
			Some(ProcState::Zombie) => "Zombie",
			Some(ProcState::Stopped) => "Stopped",
			Some(ProcState::Tracing) => "Tracing",
			Some(ProcState::Dead) => "Dead",
			Some(ProcState::Wakekill) => "Wakekill",
			Some(ProcState::Waking) => "Waking",
			Some(ProcState::Parked) => "Parked",
			Some(ProcState::Idle) => "Idle",
			None => "Unknown",
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn widths_keep_their_minimum() {
		let mut widths = Widths::default();
		widths.set(Column::Cpu, 1.0);
		assert_eq!(widths.get(Column::Cpu), Column::Cpu.min_width());
		widths.set(Column::Cpu, 200.0);
		assert_eq!(widths.get(Column::Cpu), 200.0);
	}

	#[test]
	fn usage_columns_start_descending_and_others_ascending() {
		assert!(Sort::new(Column::Memory).descending);
		assert!(!Sort::new(Column::Name).descending);
		assert!(!Sort::new(Column::Pid).descending);
	}

	#[test]
	fn clicking_the_sorted_column_reverses_it() {
		let sort = Sort::new(Column::Cpu);
		let reversed = sort.clicked(Column::Cpu);
		assert_eq!(reversed.column, Column::Cpu);
		assert!(!reversed.descending);
		assert_eq!(reversed.clicked(Column::Cpu), sort);
		// Another column starts in its own direction.
		assert_eq!(reversed.clicked(Column::Name), Sort::new(Column::Name));
	}

	#[test]
	fn direction_applies_to_usage() {
		let light = Usage {
			cpu: 1.0,
			..Usage::default()
		};
		let heavy = Usage {
			cpu: 2.0,
			..Usage::default()
		};
		let descending = Sort::new(Column::Cpu);
		assert_eq!(
			descending.compare_usage(&heavy, &light),
			Some(Ordering::Less)
		);
		assert_eq!(
			descending
				.clicked(Column::Cpu)
				.compare_usage(&heavy, &light),
			Some(Ordering::Greater)
		);
		assert_eq!(Sort::new(Column::Pid).compare_usage(&heavy, &light), None);
	}
}
