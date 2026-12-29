//! Groups kernel threads into families by name, since there are hundreds of
//! them and most are per-CPU or per-device copies.

use std::collections::HashMap;

use crate::ui::process_tree::usage::Usage;

/// Kernel threads sharing a name prefix, such as `kworker` or `irq`.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelFamily {
	pub name: String,
	pub count: usize,
	/// The sum over the family's threads.
	pub usage: Usage,
}

/// Replaces `out` with the families of `threads` (name and usage), the
/// largest first, then by name.
///
/// A family is the part before a `/` (`kworker/0:1`), the name without
/// trailing digits (`ksoftirqd0`), or, when at least two threads share it,
/// the part before the first `-` or `_` (`irq-12`, `irq-13`). Other threads
/// form a family of their own, under their full name.
pub fn families<'a>(threads: impl Iterator<Item = (&'a str, Usage)>, out: &mut Vec<KernelFamily>) {
	let mut families = HashMap::<&str, (usize, Usage)>::new();
	// By separator prefix: the last name seen, and the count and usage.
	let mut prefixed = HashMap::<&str, (&str, usize, Usage)>::new();
	let mut add = |family, count, usage| {
		let entry: &mut (usize, Usage) = families.entry(family).or_default();
		entry.0 += count;
		entry.1 += usage;
	};

	for (name, usage) in threads {
		let family = name.split_once('/').map(|(family, _)| family).or_else(|| {
			let without_digits = name.trim_end_matches(char::is_numeric);
			(without_digits != name).then_some(without_digits)
		});
		if let Some(family) = family {
			add(family, 1, usage);
		} else if let Some((prefix, _)) = name.split_once(['-', '_']) {
			let entry = prefixed
				.entry(prefix)
				.or_insert((name, 0, Usage::default()));
			entry.0 = name;
			entry.1 += 1;
			entry.2 += usage;
		} else {
			add(name, 1, usage);
		}
	}

	// A prefix only one thread has isn't a family; show the full name.
	for (prefix, (name, count, usage)) in prefixed {
		if count > 1 {
			add(prefix, count, usage);
		} else {
			add(name, 1, usage);
		}
	}

	out.clear();
	out.extend(
		families
			.into_iter()
			.map(|(name, (count, usage))| KernelFamily {
				name: name.to_owned(),
				count,
				usage,
			}),
	);
	out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run(names: &[&str]) -> Vec<(String, usize)> {
		let mut out = Vec::new();
		families(names.iter().map(|&name| (name, Usage::default())), &mut out);
		out.into_iter().map(|f| (f.name, f.count)).collect()
	}

	fn expected(families: &[(&str, usize)]) -> Vec<(String, usize)> {
		families
			.iter()
			.map(|&(name, count)| (name.to_owned(), count))
			.collect()
	}

	#[test]
	fn groups_by_slash() {
		assert_eq!(
			run(&["kworker/0:1", "kworker/1:0H", "kworker/u8:2"]),
			expected(&[("kworker", 3)])
		);
	}

	#[test]
	fn groups_by_trailing_digits() {
		assert_eq!(
			run(&["ksoftirqd0", "ksoftirqd1"]),
			expected(&[("ksoftirqd", 2)])
		);
	}

	#[test]
	fn groups_by_separator_prefix_when_shared() {
		assert_eq!(run(&["irq-a", "irq-b", "irq-c"]), expected(&[("irq", 3)]));
	}

	#[test]
	fn single_prefix_falls_back_to_full_name() {
		assert_eq!(
			run(&["khugepaged", "oom_reaper"]),
			expected(&[("khugepaged", 1), ("oom_reaper", 1)])
		);
	}

	#[test]
	fn sorts_by_count_then_name() {
		assert_eq!(
			run(&["b/1", "a/1", "c/1", "c/2"]),
			expected(&[("c", 2), ("a", 1), ("b", 1)])
		);
	}

	#[test]
	fn sums_usage() {
		let mut out = Vec::new();
		let usage = |cpu| Usage {
			cpu,
			memory_bytes: 1,
			..Usage::default()
		};
		families(
			[("kworker/0", usage(1.0)), ("kworker/1", usage(2.0))].into_iter(),
			&mut out,
		);
		assert_eq!(
			out[0].usage,
			Usage {
				cpu: 3.0,
				memory_bytes: 2,
				..Usage::default()
			}
		);
	}
}
