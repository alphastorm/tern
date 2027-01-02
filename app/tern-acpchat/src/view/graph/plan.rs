//! Reads a table of numbers into a [`Plan`].
//!
//! It is strict: a column counts as a measure only when every cell in it is a
//! number of one unit or blank, and identifiers, versions, dates, ranges and
//! mixed units are no numbers.

use std::borrow::Cow;

use stencil_markdown::{Cell, Inline, plain};

/// The fewest rows worth a chart.
const MIN_ROWS: usize = 3;
/// The most categories bars are drawn for.
const MAX_BARS: usize = 24;
/// The most points a line is drawn through.
const MAX_POINTS: usize = 200;

/// What a table's chart shows.
#[derive(Debug, PartialEq)]
pub struct Plan {
	/// The label column's header.
	pub axis:     String,
	/// Each row's label.
	pub labels:   Vec<String>,
	/// The labels run in a sequence (dates, steps, sizes): lines, not bars.
	pub ordered:  bool,
	/// The columns of numbers, a value per label.
	pub measures: Vec<Measure>,
}

/// A column of numbers.
#[derive(Debug, PartialEq)]
pub struct Measure {
	/// Its header.
	pub name:   String,
	/// What its values are of; values of one kind compare.
	pub kind:   String,
	/// Its values by row; `None` where the cell is blank.
	pub values: Vec<Option<Number>>,
}

impl Measure {
	/// Its numbers, blanks left out.
	pub fn numbers(&self) -> impl Iterator<Item = &Number> {
		self.values.iter().flatten()
	}

	/// The largest magnitude in it.
	pub fn peak(&self) -> f64 {
		self.numbers().map(|n| n.value.abs()).fold(0.0, f64::max)
	}
}

/// A number as a cell writes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Number {
	/// Its value in its kind's base unit (seconds, bytes).
	pub value: f64,
	/// The cell's figure, a trailing note in parentheses left out.
	pub text:  String,
	/// Its unit.
	pub unit:  Unit,
}

/// A unit of measure.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
	/// What it measures: `time`, `bytes`, `%`, a currency sign or the unit's
	/// own word; empty for a bare count.
	pub kind:  Cow<'static, str>,
	/// How many base units it is.
	pub scale: f64,
	/// It as written.
	pub text:  String,
}

/// The plan of the table `head` over `rows`; `None` when its numbers make no
/// chart.
pub fn plan(head: &[Vec<Inline<'_>>], rows: &[Vec<Cell<'_>>]) -> Option<Plan> {
	let headers: Vec<String> = head.iter().map(|h| plain(h).trim().to_owned()).collect();
	let mut grid: Vec<Vec<Cow<'_, str>>> = rows
		.iter()
		.map(|row| {
			row.iter()
				.map(|cell| match cell {
					Cell::Inline(content) => plain(content),
					Cell::Severity { text, .. } => Cow::Borrowed(*text),
				})
				.collect()
		})
		.collect();
	// A leading row number labels nothing.
	let at = usize::from(headers.first().is_some_and(|h| is_ordinal(h)));
	let axis = headers.get(at)?;
	while grid
		.pop_if(|row| row.get(at).is_some_and(|l| is_total(l)))
		.is_some()
	{}
	if grid.len() < MIN_ROWS {
		return None;
	}
	let mut labels: Vec<String> = grid
		.iter()
		.map(|row| row.get(at).map_or("", |l| l.trim()).to_owned())
		.collect();
	let mut sorted: Vec<&str> = labels.iter().map(String::as_str).collect();
	sorted.sort_unstable();
	if is_blank(sorted[0]) || sorted.array_windows().any(|[a, b]| a == b) {
		return None;
	}
	let identifies = names_ids(axis);
	let sequence = if identifies { None } else { sequence(&labels) };
	// Loose numbers in front are a measure without a label.
	if sequence.is_none() && !identifies && labels.iter().all(|l| number(l).is_some()) {
		return None;
	}
	if labels.len()
		> if sequence.is_some() {
			MAX_POINTS
		} else {
			MAX_BARS
		} {
		return None;
	}
	// Rows of different things (`Metric | Value`) compare only by a unit.
	let mixed = is_any(axis, &[
		"metric",
		"measure",
		"stat",
		"statistic",
		"property",
		"parameter",
		"setting",
		"config",
		"field",
		"key",
		"",
	]);
	let mut measures: Vec<Measure> = headers
		.iter()
		.enumerate()
		.skip(at + 1)
		.filter_map(|(column, name)| measure(name, &grid, column))
		.filter(|m| !(mixed && sequence.is_none() && m.kind.is_empty()))
		.collect();
	if measures.is_empty() {
		return None;
	}
	// Newest first in the table reads left to right in the chart.
	if sequence == Some(Direction::Down) {
		labels.reverse();
		for m in &mut measures {
			m.values.reverse();
		}
	}
	Some(Plan { axis: axis.clone(), labels, ordered: sequence.is_some(), measures })
}

/// Column `column` of `grid` as a measure named `name`.
fn measure(name: &str, grid: &[Vec<Cow<'_, str>>], column: usize) -> Option<Measure> {
	if names_ids(name) || is_any(name, &["year", "step", "version"]) {
		return None;
	}
	let mut values = Vec::with_capacity(grid.len());
	for row in grid {
		let cell = row.get(column).map_or("", |c| c.trim());
		values.push(if is_blank(cell) {
			None
		} else {
			Some(number(cell)?)
		});
	}
	// `Latency (ms)` over bare numbers.
	if let Some(unit) = header_unit(name) {
		for n in values
			.iter_mut()
			.flatten()
			.filter(|n| n.unit.text.is_empty())
		{
			n.value *= unit.scale;
			n.unit = unit.clone();
		}
	}
	let found = values.iter().flatten().count();
	// A bare zero is zero of any unit.
	let kind = values
		.iter()
		.flatten()
		.find(|n| n.value != 0.0)?
		.unit
		.kind
		.clone()
		.into_owned();
	let one_kind = values
		.iter()
		.flatten()
		.all(|n| n.unit.kind == kind || n.value == 0.0 && n.unit.kind.is_empty());
	let first = values.iter().flatten().next()?.value;
	let differs = values.iter().flatten().any(|n| n.value != first);
	(found >= MIN_ROWS && (values.len() - found) * 3 <= values.len() && one_kind && differs)
		.then(|| Measure { name: name.to_owned(), kind, values })
}

/// The number the whole of `cell` writes, a note in parentheses after it aside.
fn number(cell: &str) -> Option<Number> {
	let text = match cell.split_once('(') {
		Some((figure, note)) if note.ends_with(')') => figure.trim_end(),
		_ => cell.trim(),
	};
	if let Some((value, unit)) = quantity(text) {
		return Some(Number { value, text: text.to_owned(), unit });
	}
	// `2m 14s`: parts of one time.
	let mut total = 0.0;
	let mut last: Option<Unit> = None;
	for part in text.split_whitespace() {
		let (value, unit) = quantity(part)?;
		if unit.kind != "time" || last.as_ref().is_some_and(|l| l.scale <= unit.scale) {
			return None;
		}
		total += value;
		last = Some(unit);
	}
	Some(Number { value: total, text: text.to_owned(), unit: last? })
}

/// One figure and its unit: `~1,204`, `−3.5%`, `$1.2M`, `12 ms`.
fn quantity(text: &str) -> Option<(f64, Unit)> {
	let text = text.trim_start_matches(['~', '≈']).trim_start();
	let (negative, text) = signed(text);
	let currency = text
		.chars()
		.next()
		.filter(|c| matches!(c, '$' | '€' | '£' | '¥'));
	let text = currency.map_or(text, |c| text[c.len_utf8()..].trim_start());
	let (magnitude, rest) = digits(text)?;
	let word = rest.trim();
	let mut unit = if word.is_empty() {
		Unit { kind: Cow::Borrowed(""), scale: 1.0, text: String::new() }
	} else {
		unit(word)?
	};
	if let Some(sign) = currency {
		unit.scale = match word {
			"" => 1.0,
			"B" | "bn" => 1e9,
			_ if unit.kind.is_empty() => unit.scale,
			_ => return None,
		};
		unit.kind = Cow::Owned(sign.to_string());
	}
	let value = magnitude * unit.scale;
	Some((if negative { -value } else { value }, unit))
}

/// Whether `text` leads with a minus, and what follows its sign.
fn signed(text: &str) -> (bool, &str) {
	match text.strip_prefix(['-', '−']) {
		Some(rest) => (true, rest),
		None => (false, text.strip_prefix('+').unwrap_or(text)),
	}
}

/// The plain decimal `text` starts with, thousands grouped by commas or not,
/// and what follows it. `None` for a leading zero (`007`) and a comma that
/// groups no thousands (`3,5`).
fn digits(text: &str) -> Option<(f64, &str)> {
	let run = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
	let whole = run(text);
	if whole == 0 || whole > 1 && text.starts_with('0') {
		return None;
	}
	let mut plain = text[..whole].to_owned();
	let mut rest = &text[whole..];
	while let Some(group) = rest.strip_prefix(',') {
		if run(group) != 3 || plain.len() > 15 {
			return None;
		}
		plain.push_str(&group[..3]);
		rest = &group[3..];
	}
	if let Some(fraction) = rest.strip_prefix('.') {
		let len = run(fraction);
		if len == 0 {
			return None;
		}
		plain.push('.');
		plain.push_str(&fraction[..len]);
		rest = &fraction[len..];
	}
	plain.parse().ok().map(|n| (n, rest))
}

/// The unit `word` names; any other single word is a unit of its own.
fn unit(word: &str) -> Option<Unit> {
	let (kind, scale) = match word {
		"%" => ("%", 1.0),
		"x" | "X" | "×" => ("×", 1.0),
		"ns" => ("time", 1e-9),
		"us" | "µs" | "μs" => ("time", 1e-6),
		"ms" => ("time", 1e-3),
		"s" | "sec" | "secs" | "seconds" => ("time", 1.0),
		"m" | "min" | "mins" | "minutes" => ("time", 60.0),
		"h" | "hr" | "hrs" | "hours" => ("time", 3_600.0),
		"d" | "days" => ("time", 86_400.0),
		"B" | "bytes" => ("bytes", 1.0),
		"KB" | "kB" => ("bytes", 1e3),
		"MB" => ("bytes", 1e6),
		"GB" => ("bytes", 1e9),
		"TB" => ("bytes", 1e12),
		"KiB" => ("bytes", 1_024.0),
		"MiB" => ("bytes", 1_048_576.0),
		"GiB" => ("bytes", 1_073_741_824.0),
		"TiB" => ("bytes", 1_099_511_627_776.0),
		"k" | "K" => ("", 1e3),
		"M" => ("", 1e6),
		_ => {
			let names = word.chars().count() <= 12
				&& word.starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '°'))
				&& word
					.chars()
					.all(|c| c.is_alphabetic() || matches!(c, '/' | '°'));
			return names.then(|| Unit {
				kind:  Cow::Owned(word.to_owned()),
				scale: 1.0,
				text:  word.to_owned(),
			});
		},
	};
	Some(Unit { kind: Cow::Borrowed(kind), scale, text: word.to_owned() })
}

/// The known unit a header names in brackets: `Latency (ms)`, `Size [MB]`.
fn header_unit(name: &str) -> Option<Unit> {
	let inner = name
		.strip_suffix(')')
		.and_then(|n| n.rsplit_once('('))
		.or_else(|| name.strip_suffix(']').and_then(|n| n.rsplit_once('[')))?
		.1
		.trim();
	if matches!(inner, "$" | "€" | "£" | "¥") {
		return Some(Unit { kind: Cow::Owned(inner.to_owned()), scale: 1.0, text: String::new() });
	}
	unit(inner).filter(|u| matches!(u.kind, Cow::Borrowed(_)))
}

/// Which way a sequence runs down the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
	Up,
	Down,
}

/// The direction `labels` run in when they are one sequence.
fn sequence(labels: &[String]) -> Option<Direction> {
	let places: Vec<(Cow<'_, str>, f64)> = labels.iter().map(|l| place(l)).collect::<Option<_>>()?;
	if places.array_windows().any(|[a, b]| a.0 != b.0) {
		return None;
	}
	if places.array_windows().all(|[a, b]| a.1 < b.1) {
		return Some(Direction::Up);
	}
	places
		.array_windows()
		.all(|[a, b]| a.1 > b.1)
		.then_some(Direction::Down)
}

/// Where `label` stands in the sequence it names: a date, a month, a weekday,
/// a quarter, `Week 3`, or a size (`64`, `1k`, `4 KB`).
fn place(label: &str) -> Option<(Cow<'_, str>, f64)> {
	const MONTHS: [&str; 12] = [
		"january",
		"february",
		"march",
		"april",
		"may",
		"june",
		"july",
		"august",
		"september",
		"october",
		"november",
		"december",
	];
	const DAYS: [&str; 7] =
		["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
	const STEPS: [&str; 10] =
		["day", "week", "month", "quarter", "year", "step", "epoch", "iteration", "round", "sprint"];
	if let Some(date) = iso_date(label) {
		return Some((Cow::Borrowed("date"), date));
	}
	if let Some(n) = number(label) {
		return Some((n.unit.kind, n.value));
	}
	let lower = label.to_lowercase();
	let (word, rest) = lower.split_once(' ').unwrap_or((&lower, ""));
	let named = |names: &[&str]| {
		let word = word.trim_end_matches('.');
		names
			.iter()
			.position(|n| word.len() >= 3 && n.starts_with(word))
			.map(|i| i as f64)
	};
	let year = || match rest {
		"" => Some(0.0),
		year => (year.len() == 4).then(|| year.parse().ok()).flatten(),
	};
	if let Some(month) = named(&MONTHS) {
		return year().map(|y: f64| (Cow::Borrowed("month"), y.mul_add(12.0, month)));
	}
	if rest.is_empty()
		&& let Some(day) = named(&DAYS)
	{
		return Some((Cow::Borrowed("weekday"), day));
	}
	if let Some(quarter) = word.strip_prefix('q').and_then(|q| q.parse::<u8>().ok())
		&& (1..=4).contains(&quarter)
	{
		return year().map(|y| (Cow::Borrowed("quarter"), y.mul_add(4.0, f64::from(quarter))));
	}
	let step = STEPS.into_iter().find(|s| *s == word)?;
	rest
		.parse::<u32>()
		.ok()
		.map(|n| (Cow::Borrowed(step), f64::from(n)))
}

/// `2026-12` or `2026-12-31` as a number that grows with the date.
fn iso_date(label: &str) -> Option<f64> {
	let mut parts = label.split('-');
	let mut part = |len: usize| {
		parts.next().map(|p| {
			if p.len() == len {
				p.parse::<u16>().ok()
			} else {
				None
			}
		})
	};
	let (year, month, day) = (part(4)??, part(2)??, part(2));
	let day = match day {
		Some(day) => day?,
		None => 0,
	};
	(parts.next().is_none() && (1..=12).contains(&month) && day <= 31)
		.then(|| f64::from(year).mul_add(372.0, f64::from(month).mul_add(31.0, f64::from(day))))
}

/// Whether `cell` holds no value.
fn is_blank(cell: &str) -> bool {
	is_any(cell, &["", "-", "–", "—", "n/a", "na", "none", "null", "?", "…", "...", "tbd", "·"])
}

/// Whether `label` names a row that sums the others up.
fn is_total(label: &str) -> bool {
	let label = label.trim().trim_end_matches(':');
	let first = label.split_whitespace().next().unwrap_or_default();
	is_any(first, &["total", "totals", "subtotal", "sum"])
		|| is_any(label, &[
			"grand total",
			"average",
			"avg",
			"mean",
			"median",
			"geomean",
			"overall",
			"all",
		])
}

/// Whether header `name` counts the rows.
fn is_ordinal(name: &str) -> bool {
	is_any(name, &["#", "no", "no.", "nr", "nr.", "rank", "index", "idx"])
}

/// Whether the numbers under header `name` identify things, not measure them.
fn names_ids(name: &str) -> bool {
	let last = name.split_whitespace().next_back().unwrap_or_default();
	is_ordinal(last)
		|| is_any(last, &[
			"id", "ids", "port", "pid", "line", "pr", "issue", "commit", "row", "priority", "status",
			"code", "seed", "page", "phone",
		])
}

/// Whether `text` is one of `words`, whatever its case.
fn is_any(text: &str, words: &[&str]) -> bool {
	let text = text.trim();
	words.iter().any(|w| w.eq_ignore_ascii_case(text))
}
