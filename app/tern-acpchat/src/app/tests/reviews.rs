use super::*;

fn written(id: &str, body: &str, feedback: bool) -> Value {
	json!({
		"sessionUpdate": "tool_call", "name": "write_file", "toolCallId": id,
		"kind": "edit", "title": "Write", "status": "completed",
		"rawInput": {
			"Path": format!("/chat/{id}.md"), "Content": body,
			"ArtifactMetadata": {"UserFacing": true, "RequestFeedback": feedback}
		},
	})
}

fn end(chat: &mut Chat, prompt: &str) {
	chat.answer(Some(prompt), Ok(json!({"stopReason": "end_turn"})));
}

fn key(chat: &mut Chat, name: &str) {
	chat
		.app
		.input(&mut chat.ui, tern_sdk::Input::Key(chord(name)));
}

fn head(chat: &Chat) -> String {
	chat
		.app
		.overlays
		.nodes()
		.first()
		.and_then(|node| node.props()["head"].as_str())
		.unwrap_or_default()
		.to_owned()
}

fn document_event(chat: &mut Chat, event: Value) {
	chat.app.render(&mut chat.ui);
	let bytes = format!("\x1b_tsp;e;{event}\x1b\\").into_bytes();
	chat.input.send(bytes).expect("the terminal");
	let input = chat
		.ui
		.tern
		.next(Some(Duration::ZERO))
		.expect("TSP")
		.expect("the document event");
	assert!(matches!(input, tern_sdk::Input::Msg(..)), "{event}");
	chat.app.input(&mut chat.ui, input);
}

fn note(chat: &mut Chat, text: &str) {
	document_event(
		chat,
		json!({"ev": "comment", "sf": SURFACE,
		"id": "layer.planReview.review.split.body.doc", "at": 0, "quote": "Read it", "note": text}),
	);
}

#[test]
fn artifact_only_the_latest_unanswered_revision_can_be_approved() {
	let mut chat = Chat::agy();
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("first", "# Original\n\nRead it", true));
	end(&mut chat, "plan");
	key(&mut chat, "escape");
	chat.submit("revise", Delivery::Interrupt);
	chat.act("main.tool:first", "click", Value::Null);
	let mut later = written("latest", "# New revision\n\nRead it", true);
	later["rawInput"]["Path"] = json!("/chat/first.md");
	chat.update_in("s1", later);
	key(&mut chat, "enter");
	assert_eq!(
		chat
			.app
			.requests
			.ids(|p| matches!(p, Pending::Prompt(_)))
			.len(),
		1
	);
	end(&mut chat, "revise");
	assert_eq!(head(&chat), "New revision");
	key(&mut chat, "escape");
	chat.act("main.tool:first", "click", Value::Null);
	assert_eq!(head(&chat), "Original");
	key(&mut chat, "enter");
	assert!(!chat.app.prompting());
	key(&mut chat, "escape");
	chat.act("main.tool:latest", "click", Value::Null);
	key(&mut chat, "enter");
	end(&mut chat, "Approved. Go ahead with the plan.");
	chat.act("main.tool:latest", "click", Value::Null);
	assert_eq!(head(&chat), "New revision");
	key(&mut chat, "enter");
	assert!(!chat.app.prompting());
}

#[test]
fn artifact_queued_comments_return_to_the_draft_when_the_chat_changes() {
	let mut chat = Chat::agy();
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("plan", "# Before\n\nRead it", true));
	end(&mut chat, "plan");
	note(&mut chat, "Keep the short example");
	chat.app.set_mode(acp::SessionModeId::new("auto"));
	key(&mut chat, "enter");
	assert_eq!(chat.app.prompts.queue.len(), 1);
	chat.submit("/new", Delivery::Interrupt);
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId":"s2"})));
	chat.reply(|p| matches!(p, Pending::SetMode(_)), Ok(json!({})));
	assert!(!chat.app.prompting(), "the new chat did not receive old feedback");
	assert!(chat.app.prompts.queue.is_empty());
	assert!(
		chat
			.app
			.draft
			.composer
			.text
			.contains("Keep the short example")
	);
}

#[test]
fn artifact_old_row_is_read_only_while_a_new_chat_is_opening() {
	let mut chat = Chat::agy();
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("plan", "# Before\n\nRead it", true));
	end(&mut chat, "plan");
	key(&mut chat, "escape");
	chat.submit("/new", Delivery::Interrupt);
	chat.act("main.tool:plan", "click", Value::Null);
	assert_eq!(head(&chat), "Before");
	key(&mut chat, "enter");
	assert!(chat.app.prompts.queue.is_empty());
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId":"s2"})));
	assert!(!chat.app.prompting());
}

#[test]
fn artifact_opens_the_latest_plan_at_turn_end_and_approval_steers() {
	let mut chat = Chat::agy();
	chat.submit("/plan a change", Delivery::Interrupt);
	chat.update_in("s1", written("old", "# Earlier", true));
	chat.update_in("s1", written("new", "# Latest\n\nDo it", true));
	assert!(head(&chat).is_empty(), "not while the turn runs");
	end(&mut chat, "/plan a change");
	assert_eq!(head(&chat), "Latest");
	chat.app.sync_status(&mut chat.ui);
	assert_eq!(
		chat.app.status.reported.as_deref(),
		Some(
			osc::status(
				osc::State::Blocked,
				Some(osc::Kind::Question),
				"agy",
				Some("Approve plan?"),
				osc::StatusMeta::default(),
			)
			.as_slice()
		)
	);
	key(&mut chat, "escape");
	assert!(!chat.app.prompting(), "Esc sends nothing");
	chat.submit("another turn", Delivery::Interrupt);
	end(&mut chat, "another turn");
	assert!(head(&chat).is_empty(), "an earlier plan never auto-opens");
	chat.submit("working", Delivery::Interrupt);
	chat.app.draft.composer.set("my draft", None);
	chat.act("main.tool:new", "click", Value::Null);
	key(&mut chat, "enter");
	let wire = chat.wire(4);
	assert_eq!(wire[3]["method"], "session/prompt");
	assert_eq!(wire[3]["params"]["prompt"][0]["text"], "Approved. Go ahead with the plan.");
	assert_eq!(chat.app.draft.composer.text, "my draft");
	chat.app.render(&mut chat.ui);
	assert!(
		chat
			.app
			.transcript
			.tool("new")
			.and_then(|tool| tool.artifact.as_ref())
			.is_some_and(|artifact| artifact.approved)
	);
}

#[test]
fn artifact_comments_remain_literal_and_in_reading_order_after_sign_in() {
	let mut chat = Chat::agy();
	std::fs::write(chat.app.launch.cwd.join("private"), "do not attach").expect("fixture");
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("plan", "# Title\nFirst\nSecond @private\nThird", true));
	end(&mut chat, "plan");
	let doc = "layer.planReview.review.split.body.doc";
	for (at, quote, note) in
		[(6, "Second @private", "fix"), (0, "First", "one"), (22, "Third", "omit")]
	{
		document_event(
			&mut chat,
			json!({"ev":"comment", "sf":SURFACE, "id":doc, "at":at, "quote":quote, "note":note}),
		);
	}
	document_event(
		&mut chat,
		json!({"ev":"comment", "sf":SURFACE, "id":doc, "comment":"c1", "note":"two"}),
	);
	document_event(&mut chat, json!({"ev":"uncomment", "sf":SURFACE, "id":doc, "comment":"c3"}));
	chat.act("layer.planReview.review.dock.approve.main", "click", Value::Null);
	let wire = chat.wire(2);
	let blocks = wire[1]["params"]["prompt"]
		.as_array()
		.expect("review prompt");
	assert_eq!(blocks.len(), 1);
	assert!(
		blocks[0]["text"]
			.as_str()
			.is_some_and(|text| text.ends_with("> First\n\none\n\n> Second @private\n\ntwo"))
	);
	assert!(head(&chat).is_empty());
	let text = blocks[0]["text"].as_str().expect("quoted feedback");
	chat.answer(Some(text), Err(RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required")));
	chat.sign_in();
	assert_eq!(chat.wire(3)[2]["params"]["prompt"], wire[1]["params"]["prompt"]);
}

#[test]
fn artifact_refused_comments_survive_later_alongside_the_draft() {
	let mut chat = Chat::agy();
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("plan", "# Example\n\nRead it", true));
	end(&mut chat, "plan");
	note(&mut chat, "Keep this detail");
	chat.app.draft.composer.set("My separate draft", None);
	key(&mut chat, "enter");
	let sent = chat.wire(2);
	let feedback = sent[1]["params"]["prompt"][0]["text"]
		.as_str()
		.expect("feedback");
	chat.answer(
		Some(feedback),
		Err(RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required")),
	);
	key(&mut chat, "escape");
	assert!(!chat.app.prompting());
	assert_eq!(chat.app.draft.composer.text, "My separate draft");
	chat.app.open_auth();
	chat.sign_in();
	assert!(chat.app.prompting(), "sign-in re-sent the retained comments");
	assert_eq!(chat.wire(3)[2]["params"]["prompt"], sent[1]["params"]["prompt"]);
	assert_eq!(chat.app.draft.composer.text, "My separate draft");
}

#[test]
fn artifact_steered_comments_refused_for_sign_in_are_also_retained() {
	let mut chat = Chat::agy();
	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("plan", "# Example\n\nRead it", true));
	end(&mut chat, "plan");
	key(&mut chat, "escape");
	chat.submit("other question", Delivery::Interrupt);
	chat.act("main.tool:plan", "click", Value::Null);
	note(&mut chat, "Keep this detail");
	key(&mut chat, "enter");
	let sent = chat.wire(3);
	let feedback = sent[2]["params"]["prompt"][0]["text"]
		.as_str()
		.expect("feedback");
	chat.reply(
		|p| matches!(p, Pending::Prompt(t) if t.as_ref().is_none_or(|t| t.text == feedback)),
		Err(RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required")),
	);
	end(&mut chat, "other question");
	key(&mut chat, "escape");
	chat.app.open_auth();
	chat.sign_in();
	assert!(chat.app.prompting(), "sign-in re-sent the retained comments");
	assert_eq!(chat.wire(4)[3]["params"]["prompt"], sent[2]["params"]["prompt"]);
}

#[test]
fn artifact_auto_review_leaves_other_sheets_drafts_and_child_writes_alone() {
	let mut chat = Chat::agy();
	chat.submit("ignore", Delivery::Interrupt);
	let mut failed = written("failed", "# Failed", true);
	failed["status"] = json!("failed");
	let mut private = written("private", "# Private", true);
	private["rawInput"]["ArtifactMetadata"]["UserFacing"] = json!(false);
	let child = written("00000000-0000-0000-0000-000000000001:write", "# Child", true);
	for discarded in [failed, private, child] {
		chat.update_in("s1", discarded);
	}
	end(&mut chat, "ignore");
	assert!(head(&chat).is_empty());
	assert!(chat.app.transcript.artifacts(false).next().is_none());

	chat.submit("first", Delivery::Interrupt);
	chat.update_in("s1", written("first", "# Draft blocked it", true));
	chat.app.draft.composer.set("draft", None);
	end(&mut chat, "first");
	assert!(head(&chat).is_empty());
	chat.app.draft.composer.set("", None);
	chat.submit("second", Delivery::Interrupt);
	chat.update_in("s1", written("second", "# Help blocked it", true));
	chat.submit("/help", Delivery::Interrupt);
	let help = chat.app.overlays.nodes();
	assert_eq!(help.len(), 1);
	end(&mut chat, "second");
	assert_eq!(chat.app.overlays.nodes().len(), 1);
	key(&mut chat, "escape");
	assert!(head(&chat).is_empty());
	chat.submit("/artifact", Delivery::Interrupt);
	key(&mut chat, "enter");
	assert_eq!(head(&chat), "Help blocked it");
}

#[test]
fn artifact_picker_lists_the_latest_version_of_each_document_and_reports_do_not_send() {
	let mut chat = Chat::agy();
	chat.submit("/artifact", Delivery::Interrupt);
	assert!(!chat.app.prompting());
	assert!(
		chat
			.app
			.transcript
			.items()
			.iter()
			.any(|item| matches!(&item.entry,
				Entry::Notice { text, .. } if text == "No plans or reports in this chat yet."
			))
	);
	chat.submit("report", Delivery::Interrupt);
	chat.update_in("s1", written("report", "# Findings\n\nAll good", false));
	end(&mut chat, "report");
	assert!(head(&chat).is_empty());
	chat.submit("/artifact", Delivery::Interrupt);
	assert_eq!(head(&chat), "Findings");
	key(&mut chat, "enter");
	assert!(!chat.app.prompting());
	key(&mut chat, "escape");

	chat.submit("plan", Delivery::Interrupt);
	chat.update_in("s1", written("original", "# Original", true));
	let mut revision = written("revision", "# Revised", true);
	revision["rawInput"]["Path"] = json!("/chat/original.md");
	chat.update_in("s1", revision);
	end(&mut chat, "plan");
	key(&mut chat, "escape");
	chat.submit("/artifact", Delivery::Interrupt);
	assert_eq!(chat.app.overlays.nodes()[0].props()["total"], 2);
	key(&mut chat, "enter");
	assert_eq!(head(&chat), "Revised");
}

#[test]
fn artifact_does_not_take_an_advertised_command_or_offer_one_to_custom_agents() {
	let chat = Chat::agy();
	assert!(
		chat
			.app
			.all_commands()
			.iter()
			.any(|cmd| cmd.name == "artifact")
	);
	for advertised in [true, false] {
		let mut chat = Chat::agy();
		if advertised {
			chat.update_in(
				"s1",
				json!({"sessionUpdate": "available_commands_update",
				"availableCommands": [{"name": "artifact", "description": "Agent files"}]}),
			);
		} else {
			chat.app.launch.agent.source = Source::Custom;
		}
		let commands = chat.app.all_commands();
		let rows: Vec<_> = commands
			.iter()
			.filter(|cmd| cmd.name == "artifact")
			.map(|cmd| &*cmd.about)
			.collect();
		assert_eq!(
			rows,
			if advertised {
				vec!["Agent files"]
			} else {
				vec![]
			}
		);
		chat.submit("/artifact", Delivery::Interrupt);
		assert_eq!(chat.wire(1)[0]["params"]["prompt"][0]["text"], "/artifact");
	}
}

#[test]
fn artifact_edits_read_the_current_file_instead_of_the_old_diff() {
	use crate::agy::history::tests::SESSION;

	let home = tempfile::tempdir().expect("home");
	let folder = home
		.path()
		.join(".gemini/antigravity-cli/brain")
		.join(SESSION);
	std::fs::create_dir_all(&folder).expect("artifact directory");
	let file = folder.join("plan.md");
	let mut chat = Chat::agy();
	chat.app.home = Some(home.path().to_owned());
	chat.app.session.id = Some(acp::SessionId::new(SESSION));
	let (wake, woken) = flume::bounded(1);
	chat.app.tsp.waker.set(Wake::Channel(wake));
	chat.update_in(
		SESSION,
		json!({
			"sessionUpdate":"tool_call", "name":"edit_file", "status":"completed",
			"kind":"edit", "title":"Edit", "toolCallId":"edit",
			"rawInput":{"Path":file, "Edits":[{"Target":"a","Replacement":"b"}],
				"ArtifactMetadata":{"UserFacing":true,"RequestFeedback":true}},
			"content":[{"type":"diff","path":file,"newText":"# At the time"}]
		}),
	);
	fn contains(nodes: &[Node<Msg>], text: &str) -> bool {
		nodes.iter().any(|node| {
			(node.kind() == "doc"
				&& node.props()["text"]
					.as_str()
					.is_some_and(|body| body.trim() == text))
				|| contains(node.child_nodes(), text)
		})
	}
	for (body, title, text) in
		[("# Revised\n\nRead me", "Revised", "Read me"), ("No heading", "plan.md", "No heading")]
	{
		std::fs::write(&file, body).expect("current file");
		chat.submit("/artifact", Delivery::Interrupt);
		let deadline = Instant::now() + Duration::from_secs(3);
		while !contains(&chat.app.overlays.nodes(), text) {
			woken.recv_deadline(deadline).expect("the new document");
			chat.app.poll(&mut chat.ui);
		}
		assert_eq!(head(&chat), title);
		key(&mut chat, "escape");
	}
}

#[test]
fn artifact_background_preview_cannot_replace_the_outline_of_a_live_write() {
	use crate::agy::history::tests::SESSION;

	let home = tempfile::tempdir().expect("home");
	let dir = home
		.path()
		.join(".gemini/antigravity-cli/brain")
		.join(SESSION);
	std::fs::create_dir_all(&dir).expect("artifacts");
	let file = dir.join("plan.md");
	std::fs::write(&file, "# An earlier title in the local file").expect("plan");
	let mut chat = Chat::agy();
	chat.app.home = Some(home.path().to_owned());
	chat.app.session.id = Some(acp::SessionId::new(SESSION));
	let (wake, woken) = flume::bounded(1);
	chat.app.tsp.waker.set(Wake::Channel(wake));
	let mut update = written("write", "", false);
	update["rawInput"]["Path"] = json!(file);
	update["rawInput"]
		.as_object_mut()
		.expect("arguments")
		.remove("Content");
	chat.update_in(SESSION, update.clone());
	woken
		.recv_timeout(Duration::from_secs(3))
		.expect("preview completed");
	update["rawInput"]["Content"] = json!("# A");
	chat.update_in(SESSION, update);
	chat.app.poll(&mut chat.ui);
	chat.submit("/artifact", Delivery::Interrupt);
	assert_eq!(head(&chat), "A");
}

#[test]
fn artifact_opened_during_load_is_read_from_the_shown_chat() {
	use crate::agy::history::tests::SESSION;

	let home = tempfile::tempdir().expect("home");
	let dir = home
		.path()
		.join(".gemini/antigravity-cli/brain")
		.join(SESSION);
	std::fs::create_dir_all(&dir).expect("artifacts");
	let file = dir.join("edited.md");
	std::fs::write(&file, "# From the loaded conversation").expect("report");
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	chat.app.home = Some(home.path().to_owned());
	let (wake, woken) = flume::bounded(1);
	chat.app.tsp.waker.set(Wake::Channel(wake));
	chat.app.reopen(acp::SessionId::new(SESSION));
	let mut update = written("edit", "", false);
	update["name"] = json!("edit_file");
	update["rawInput"]["Path"] = json!(file);
	chat.update_in(SESSION, update);
	for opened in [false, true] {
		chat.submit("/artifact", Delivery::Interrupt);
		let deadline = Instant::now() + Duration::from_secs(3);
		while head(&chat) != "From the loaded conversation" {
			woken.recv_deadline(deadline).expect("edited text");
			chat.app.poll(&mut chat.ui);
		}
		key(&mut chat, "escape");
		if !opened {
			chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
		}
	}
}
