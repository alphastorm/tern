use std::borrow::Cow;

use stencil_markdown::{Block, parse};

use super::{
	plan::{Plan, plan},
	with_charts,
};

/// The plan of Markdown table `source`.
fn planned(source: &str) -> Option<Plan> {
	let options = stencil_markdown::Options { math: super::Math::Off, ..Default::default() };
	let document = parse(source, &options);
	let Some(Block::Table { head, rows, .. }) = document.blocks.last() else {
		panic!("no table in {source}");
	};
	plan(head, rows)
}

/// Measure `name`'s values.
fn values(plan: &Plan, name: &str) -> Vec<Option<f64>> {
	let m = plan
		.measures
		.iter()
		.find(|m| m.name == name)
		.unwrap_or_else(|| panic!("no measure {name}"));
	m.values
		.iter()
		.map(|v| v.as_ref().map(|n| n.value))
		.collect()
}

/// The SVG sources in `text`.
fn drawings(text: &str) -> Vec<String> {
	let options = stencil_markdown::Options { recover_svg: true, ..Default::default() };
	parse(text, &options)
		.blocks
		.iter()
		.filter_map(|b| match b {
			Block::Svg { source, closed: true } => Some(source.to_string()),
			_ => None,
		})
		.collect()
}

const TABLE: &str = "| Model | Cost |\n|---|---|\n| a | $3 |\n| b | $5 |\n| c | $9 |\n";

#[test]
fn cells_read_as_numbers_of_one_base_unit() {
	let p = planned(
		"| Build | Time | Size (MB) | Cost | Change | Hits |\n|-|-|-|-|-|-|\n| a | 900 ms | 1.5 | \
		 $1.2k | −3.5% | ~1,204 |\n| **b** | 1m 30s | 2 | $900 | +4% | 12k (peak) |\n| c | 0 | – | \
		 $1B | 0% | 3 |\n| d | 2 h | 500 KB | $0.50 | 1% | 4 |",
	)
	.expect("a plan");
	assert!(!p.ordered);
	assert_eq!(p.labels, ["a", "b", "c", "d"]);
	assert_eq!(values(&p, "Time"), [Some(0.9), Some(90.0), Some(0.0), Some(7_200.0)]);
	assert_eq!(values(&p, "Size (MB)"), [Some(1.5e6), Some(2e6), None, Some(5e5)]);
	assert_eq!(values(&p, "Cost"), [Some(1_200.0), Some(900.0), Some(1e9), Some(0.5)]);
	assert_eq!(values(&p, "Change"), [Some(-3.5), Some(4.0), Some(0.0), Some(1.0)]);
	assert_eq!(values(&p, "Hits"), [Some(1_204.0), Some(12_000.0), Some(3.0), Some(4.0)]);
}

#[test]
fn a_column_that_is_not_all_one_kind_of_number_is_no_measure() {
	for cells in [
		["1 ms", "2 MB", "3 ms"],
		["1", "two", "3"],
		["1.2.3", "1.2.4", "1.3.0"],
		["2026-01-02", "2026-01-03", "2026-01-04"],
		["10:30", "11:30", "12:30"],
		["1-2", "2-3", "3-4"],
		["5/10", "6/10", "7/10"],
		["007", "008", "009"],
		["3,5", "4,5", "5,5"],
		["<5", "6", "7"],
		["4", "4", "4"],
		["4", "-", "-"],
	] {
		let [a, b, c] = cells;
		let table = format!("| Name | X |\n|-|-|\n| a | {a} |\n| b | {b} |\n| c | {c} |");
		assert_eq!(planned(&table), None, "{cells:?}");
	}
}

#[test]
fn identifiers_and_mixed_metrics_are_not_plotted() {
	for table in [
		"| File | Line |\n|-|-|\n| a | 10 |\n| b | 20 |\n| c | 35 |",
		"| Host | Exit code |\n|-|-|\n| a | 0 |\n| b | 1 |\n| c | 127 |",
		"| Metric | Value |\n|-|-|\n| Files | 12 |\n| Lines | 3400 |\n| Tests | 88 |",
		"| A | B |\n|-|-|\n| 5 | 1 |\n| 2 | 2 |\n| 9 | 3 |",
		"| Name | N |\n|-|-|\n| a | 1 |\n| b | 2 |",
		"| Name | N |\n|-|-|\n| a | 1 |\n| a | 2 |\n| b | 3 |",
	] {
		assert_eq!(planned(table), None, "{table}");
	}
	let timed = "| Metric | Value |\n|-|-|\n| p50 | 12 ms |\n| p95 | 40 ms |\n| p99 | 1.2 s |";
	assert_eq!(planned(timed).map(|p| p.measures.len()), Some(1));
}

#[test]
fn sums_are_left_out_and_row_numbers_skipped() {
	let p = planned(
		"| # | Crate | Lines |\n|-|-|-|\n| 1 | ui | 10 |\n| 2 | gfx | 30 |\n| 3 | vt | 20 |\n| | \
		 **Total** | 60 |",
	)
	.expect("a plan");
	assert_eq!(p.axis, "Crate");
	assert_eq!(p.labels, ["ui", "gfx", "vt"]);
	assert_eq!(values(&p, "Lines"), [Some(10.0), Some(30.0), Some(20.0)]);
}

#[test]
fn sequences_plot_in_reading_order() {
	for (labels, ordered) in [
		(["2026-12-01", "2027-01-01", "2027-02-01"], true),
		(["Jan", "Feb", "Mar"], true),
		(["Dec 2026", "Jan 2027", "Feb 2027"], true),
		(["Q3 2026", "Q4 2026", "Q1 2027"], true),
		(["Week 9", "Week 10", "Week 11"], true),
		(["512 B", "4 KB", "1 MB"], true),
		(["Nov", "Dec", "Jan"], false),
		(["Model 1", "Model 2", "Model 3"], false),
	] {
		let [a, b, c] = labels;
		let up = format!("| When | N |\n|-|-|\n| {a} | 1 |\n| {b} | 2 |\n| {c} | 3 |");
		assert_eq!(planned(&up).expect("a plan").ordered, ordered, "{labels:?}");
	}
	let down = "| Day | N |\n|-|-|\n| 2026-01-03 | 3 |\n| 2026-01-02 | 2 |\n| 2026-01-01 | 1 |";
	let p = planned(down).expect("a plan");
	assert_eq!(p.labels, ["2026-01-01", "2026-01-02", "2026-01-03"]);
	assert_eq!(values(&p, "N"), [Some(1.0), Some(2.0), Some(3.0)]);
}

#[test]
fn a_chart_follows_its_table_and_keeps_the_rest() {
	let text = format!("Costs:\n\n{TABLE}\nThen [more][m].\n\n[m]: https://example.com\n");
	let out = with_charts(&text, false);
	assert_eq!(drawings(&out).len(), 1);
	let (before, after) = out.split_once("```svg\n").expect("a fence");
	let (_, after) = after.split_once("\n```\n\n").expect("a closed fence");
	assert_eq!(format!("{before}{after}"), text);
	assert!(before.ends_with("| c | $9 |\n\n"));
	// A table ending the text without a line end still ends before the fence.
	assert_eq!(drawings(&with_charts(TABLE.trim_end(), false)).len(), 1);
}

#[test]
fn a_table_still_being_written_waits_for_its_end() {
	assert!(matches!(with_charts(TABLE, true), Cow::Borrowed(_)));
	let mut drawn = false;
	let text = format!("{TABLE}\nAnd so on.\n\nDone.");
	for end in 0..=text.len() {
		let out = with_charts(&text[..end], true);
		let now = !drawings(&out).is_empty();
		assert!(now || !drawn, "the chart went away at {end}");
		drawn = now;
	}
	assert!(drawn);
}

#[test]
fn tables_in_code_and_ones_the_agent_drew_get_no_chart() {
	for text in [
		format!("```\n{TABLE}```\n"),
		format!("{TABLE}\n```mermaid\npie\n\"a\": 1\n```\n"),
		format!("{TABLE}\n```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n```\n"),
		"a | b, and no table".to_owned(),
	] {
		assert!(matches!(with_charts(&text, false), Cow::Borrowed(_)), "{text}");
	}
}

#[test]
fn labels_cannot_break_out_of_the_drawing() {
	let text = "| Flag | Uses |\n|-|-|\n| `<b> & \"q\"` | 1 |\n| ``a ``` b`` | 2 |\n| \
	            日本語の長いラベル日本語の長いラベル日本語 | 3 |\n";
	let out = with_charts(text, false);
	let [svg] = &drawings(&out)[..] else {
		panic!("not one drawing in {out}");
	};
	assert!(svg.contains("&lt;b&gt; &amp; &quot;q&quot;"), "{svg}");
	assert!(svg.ends_with("</svg>"));
	assert!(svg.contains('…'));
}

#[test]
fn an_axis_spans_its_values_on_round_ticks() {
	let svg = |cells: [&str; 3]| {
		let [a, b, c] = cells;
		let table = format!("| Day | V |\n|-|-|\n| Mon | {a} |\n| Tue | {b} |\n| Wed | {c} |\n");
		drawings(&with_charts(&table, false)).remove(0)
	};
	let far = svg(["97%", "98%", "99%"]);
	assert!(far.contains(">97.0%<") && far.contains(">99.0%<") && !far.contains(">0.0%<"), "{far}");
	let money = svg(["-$1k", "$0", "$3k"]);
	assert!(money.contains(">−$1k<") && money.contains(">$3k<"), "{money}");
	let times = svg(["800 ms", "1.2 s", "2 s"]);
	assert!(times.contains(">0.0 s<") && times.contains(">2.0 s<"), "{times}");
}
