//! A folded paste's full text, anchored above its card.

use tern_sdk::{
	Key, Node,
	ui::{self, Actions, ButtonSize, ButtonVariant, Span},
};

use crate::{
	composer::{Paste, PasteSize},
	msg::Msg,
	overlay::{Action, Effect, Overlay, Step, msg},
};

/// The preview's key in the overlay stack.
pub const KEY: &str = "pasted";

/// A paste opened from its card.
pub struct Pasted {
	/// The paste to show.
	pub paste: Paste,
	/// The card's node id.
	pub card:  String,
}

impl Overlay for Pasted {
	fn key(&self) -> &str {
		KEY
	}

	fn modal(&self) -> bool {
		false
	}

	fn node(&self, _id: &str) -> Node<Msg> {
		let act = |name: &str| msg(KEY, Action::Act(name.to_owned()));
		let edit = stencil_i18n::tr!("view_dock.edit").into_owned();
		ui::overlay()
			.key(KEY)
			.role("omp.composer.chipPreview")
			.anchor(ui::Anchor::Node { id: self.card.clone(), above: true })
			.head(Span::new(self.paste.marker()).style("strong"))
			.meta(caption(self.paste.size))
			.actions(Actions::new().outside("close"))
			.on_action("close", act("close"))
			.end(
				ui::button("")
					.icon("pen")
					.variant(ButtonVariant::Quiet)
					.size(ButtonSize::Sm)
					.title(edit.as_str())
					.aria(edit)
					.on_click(act("edit")),
			)
			.child(ui::code(self.paste.text.as_ref()).key("body").wrap(true))
			.into()
	}

	fn key_press(&mut self, key: &Key) -> Step {
		if key.is("escape") || key.is("enter") {
			Step::Close
		} else {
			Step::Leave
		}
	}

	fn action(&mut self, action: Action) -> Step {
		match action {
			Action::Act(act) if act == "edit" => Step::Finish(Effect::Unfold(self.paste.number)),
			Action::Act(act) if act == "close" => Step::Close,
			_ => Step::Stay,
		}
	}
}

/// Counts the whole paste, even when only an excerpt is shown.
pub fn caption(size: PasteSize) -> String {
	match size {
		PasteSize::Characters(count) => stencil_i18n::tr!("counts.characters", count = count),
		PasteSize::Lines(count) => format!("+{}", stencil_i18n::tr!("counts.lines", count = count)),
	}
}
