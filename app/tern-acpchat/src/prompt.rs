//! A submitted draft as `session/prompt` content blocks: its text, `@path`
//! mentions, typed image paths and composer attachments.

use std::{
	collections::HashSet,
	fs,
	io::Read,
	path::{Path, PathBuf},
};

use stencil_acp::{
	acp::{
		self, AudioContent, BlobResourceContents, ContentBlock, EmbeddedResource,
		EmbeddedResourceResource, ImageContent, ResourceLink, TextContent, TextResourceContents,
	},
	ext::ImageLimits,
};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_filetype::{Class, FileType};
use stencil_image::Format;
use tern_sdk::wire::MAX_BLOB;

use crate::{
	composer::{Attachment, media_kind},
	model,
};

/// The largest `@file` embedded as a text resource; bigger ones are linked.
const EMBED_MAX: u64 = 256 * 1024;
const AUDIO_MAX: u64 = 8 * 1024 * 1024;
/// Reading beyond these bounds leaves the remaining paths in the draft.
const PICTURE_BYTES: u64 = 32 * 1024 * 1024;
const PICTURE_COUNT: usize = 20;

/// A prompt's blocks and the attachments shown in the transcript.
#[derive(Clone, Debug)]
pub struct Prompt {
	/// The `session/prompt` content: text, resource links, images.
	pub blocks:  Vec<ContentBlock>,
	/// One optional preview blob per image block, in send order.
	pub images:  Vec<Option<String>>,
	/// The images found but left out by the agent's capabilities or limits.
	pub dropped: usize,
	/// Audio, video and PDF chips in send order.
	pub media:   Vec<model::Attachment>,
}

impl Prompt {
	/// The bytes of text in its blocks, embedded files included.
	pub fn text_len(&self) -> usize {
		let text = |block: &ContentBlock| match block {
			ContentBlock::Text(text) => text.text.len(),
			ContentBlock::Resource(file) => match &file.resource {
				EmbeddedResourceResource::TextResourceContents(file) => file.text.len(),
				_ => 0,
			},
			_ => 0,
		};
		self.blocks.iter().map(text).sum()
	}

	fn media(
		&mut self,
		path: &Path,
		kind: FileType,
		relative: Option<&Path>,
		caps: &acp::PromptCapabilities,
	) {
		let Some(uri) = stencil_os::path::file_url(path) else {
			return;
		};
		if self.media.iter().any(|item| item.uri == uri) {
			return;
		}
		let mime = kind.mime();
		let name = match relative {
			Some(name) => name.to_string_lossy().replace('\\', "/"),
			None => path
				.file_name()
				.unwrap_or_default()
				.to_string_lossy()
				.into_owned(),
		};
		let audio = caps.audio && kind.class() == Class::Audio;
		let size = file_size(path);
		let limit = if audio { AUDIO_MAX } else { EMBED_MAX };
		let data = (audio || caps.embedded_context)
			.then(|| read_bounded(path, size?, limit))
			.flatten()
			.map(|bytes| STANDARD.encode(bytes));
		let block = match data {
			Some(data) if audio => ContentBlock::Audio(AudioContent::new(data, mime)),
			Some(data) => ContentBlock::Resource(EmbeddedResource::new(
				EmbeddedResourceResource::BlobResourceContents(
					BlobResourceContents::new(data, &uri).mime_type(mime),
				),
			)),
			None => ContentBlock::ResourceLink(ResourceLink::new(&name, &uri).mime_type(mime)),
		};
		self.blocks.push(block);
		self
			.media
			.push(model::Attachment { name, uri, mime: Some(mime.to_owned()), size });
	}
}

/// The blocks for draft `text` typed in `cwd` with pasted `attachments`.
///
/// - The text itself, as typed.
/// - Each `@path` (or `@'quoted path'`) naming something under `cwd`: when
///   `caps.embedded_context` and it is a UTF-8 file of at most 256 KiB, a
///   text `resource` `{uri, text, mimeType}`; else a `resource_link`
///   `{uri: "file://<abs>", name: <rel>}`.
/// - Each existing absolute path to a raster image supported by this build —
///   bare, backslash-escaped as Tern types dropped files, or quoted — and each
///   image attachment: an `image` when `caps.image`, else counted in
///   [`Prompt::dropped`]. The agent's limits apply before encoding an image. An
///   attached picture that is sent also sends its path.
/// - Audio, video and PDF attachments and explicit `@path` mentions of them
///   become audio blocks, embedded resources or links according to `caps`.
///
/// Unresolved mentions stay text. Mentions and media attachments fall back
/// to links when their contents can't be embedded.
pub fn build(
	text: &str,
	cwd: &Path,
	attachments: Vec<Attachment>,
	caps: &acp::PromptCapabilities,
	limits: ImageLimits,
) -> Prompt {
	let images_ok = caps.image;
	let mut prompt =
		Prompt { blocks: Vec::new(), images: Vec::new(), dropped: 0, media: Vec::new() };
	if !text.trim().is_empty() {
		prompt
			.blocks
			.push(ContentBlock::Text(TextContent::new(text)));
	}
	let root = fs::canonicalize(cwd).ok();
	let mut links = HashSet::new();
	let mut paths = Vec::new();
	for (mention, word) in words(text) {
		if mention {
			let Some(root) = &root else {
				continue;
			};
			let Ok(abs) = fs::canonicalize(root.join(word)) else {
				continue;
			};
			let Ok(name) = abs.strip_prefix(root) else {
				continue;
			};
			if name.is_empty() || !links.insert(abs.clone()) {
				continue;
			}
			if let Some(kind) = FileType::from_path(&abs)
				&& media_kind(kind).is_some()
				&& abs.is_file()
			{
				prompt.media(&abs, kind, Some(name), caps);
				continue;
			}
			let Some(uri) = stencil_os::path::file_url(&abs) else {
				continue;
			};
			let block = if let Some(text) = caps.embedded_context.then(|| embeddable(&abs)).flatten() {
				let contents = TextResourceContents::new(text, uri).mime_type(text_mime(&abs));
				ContentBlock::Resource(EmbeddedResource::new(
					EmbeddedResourceResource::TextResourceContents(contents),
				))
			} else {
				let name = name.to_string_lossy().replace('\\', "/");
				ContentBlock::ResourceLink(ResourceLink::new(name, uri))
			};
			prompt.blocks.push(block);
		} else if let Some(file) = file_path(&word)
			&& !paths.contains(&file)
		{
			paths.push(file);
		}
	}
	let mut files = FileAttachments::new(images_ok);
	if images_ok && !paths.is_empty() {
		// A path left in a pasted list must not bypass the budget at send time.
		for attachment in &attachments {
			if let Attachment::Image { data, path: Some(_), .. } = attachment {
				files.bytes = files.bytes.saturating_sub(data.len() as u64);
				files.pictures = files.pictures.saturating_sub(1);
			}
		}
	} else if !images_ok {
		prompt.dropped += paths.len();
	}
	let typed = paths
		.iter()
		.filter(|_| images_ok)
		.filter_map(|(path, format)| {
			let (data, kind) = files.picture(path, *format)?;
			Some(Attachment::new(data, kind.mime().to_owned()))
		});
	for attachment in typed.chain(attachments) {
		match attachment {
			Attachment::Image { data, mime, path, preview } => {
				if !images_ok
					|| limits.max_bytes.is_some_and(|max| data.len() as u64 > max)
					|| limits
						.max_images
						.is_some_and(|max| prompt.images.len() >= max)
				{
					prompt.dropped += 1;
					continue;
				}
				let image = ImageContent::new(STANDARD.encode(data), mime);
				prompt.blocks.push(ContentBlock::Image(image));
				prompt.images.push(preview.map(|p| p.blob));
				if let Some(path) = path {
					prompt
						.blocks
						.push(ContentBlock::Text(TextContent::new(path.to_string_lossy())));
				}
			},
			Attachment::Media { path, kind } => {
				prompt.media(&path, kind, None, caps);
			},
		}
	}
	prompt
}

fn file_size(path: &Path) -> Option<u64> {
	let meta = fs::metadata(path).ok()?;
	meta.is_file().then_some(meta.len())
}

fn read_bounded(path: &Path, size: u64, limit: u64) -> Option<Vec<u8>> {
	if size > limit {
		return None;
	}
	let mut data = Vec::new();
	match fs::File::open(path).and_then(|file| file.take(limit + 1).read_to_end(&mut data)) {
		Ok(n) => (n as u64 <= limit).then_some(data),
		Err(error) => {
			tracing::debug!(%error, path = %path.display(), "a mentioned file is unreadable");
			None
		},
	}
}

/// `path`'s text when it is a regular UTF-8 file of at most [`EMBED_MAX`]
/// bytes.
fn embeddable(path: &Path) -> Option<String> {
	String::from_utf8(read_bounded(path, file_size(path)?, EMBED_MAX)?).ok()
}

/// The MIME type of embedded UTF-8 text; don't advertise a binary format
/// merely because a text file has its extension.
fn text_mime(path: &Path) -> String {
	FileType::from_path(path)
		.filter(|kind| kind.is_text())
		.unwrap_or(FileType::PlainText)
		.mime()
		.to_owned()
}

/// Candidate paths paired with whether the original word began with `@`.
/// Plain words are skipped so an apostrophe in prose never opens a quote.
fn words(text: &str) -> Vec<(bool, String)> {
	let mut out = Vec::new();
	let mut rest = text;
	while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
		rest = &rest[start..];
		let (mention, body) = match rest.strip_prefix('@') {
			Some(body) => (true, body),
			None => (false, rest),
		};
		let path_like = mention || body.starts_with(['/', '\\', '\'', '"']) || drive(body);
		let parsed = path_like.then(|| word(body, mention)).flatten();
		let end = match parsed {
			Some((word, len)) => {
				out.push((mention, word));
				// Windows paths typed as they are: their backslashes are
				// separators.
				if !mention && body.starts_with(|c: char| c.is_ascii_alphabetic()) {
					out.push((false, body[..len].to_owned()));
				}
				rest.len() - body.len() + len
			},
			None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
		};
		rest = &rest[end..];
	}
	out
}

/// Whether `s` starts with a Windows drive (`C:\`, `C:/`).
const fn drive(s: &str) -> bool {
	let b = s.as_bytes();
	b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// The shell word at the start of `s` (backslash escapes, `'…'` and `"…"`
/// quoting) and its length; `None` when a quote isn't closed.
fn word(s: &str, mention: bool) -> Option<(String, usize)> {
	let mut out = String::new();
	let mut chars = s.char_indices();
	while let Some((i, c)) = chars.next() {
		match c {
			c if c.is_whitespace() => return Some((out, i)),
			'\\' => {
				let (_, c) = chars.next()?;
				if cfg!(windows) && mention && !c.is_whitespace() && !matches!(c, '\\' | '\'' | '"') {
					out.push('\\');
				}
				out.push(c);
			},
			'\'' => loop {
				match chars.next()? {
					(_, '\'') => break,
					(_, c) => out.push(c),
				}
			},
			'"' => loop {
				match chars.next()? {
					(_, '"') => break,
					(_, '\\') => {
						let (_, c) = chars.next()?;
						if !matches!(c, '"' | '\\' | '$' | '`') {
							out.push('\\');
						}
						out.push(c);
					},
					(_, c) => out.push(c),
				}
			},
			c => out.push(c),
		}
	}
	Some((out, s.len()))
}

/// The file attachments from one paste or drop, with a shared picture budget.
pub struct FileAttachments {
	bytes:    u64,
	pictures: usize,
}

impl FileAttachments {
	/// Pictures need an agent that can take images; other media still attach.
	pub const fn new(images: bool) -> Self {
		Self { bytes: PICTURE_BYTES, pictures: if images { PICTURE_COUNT } else { 0 } }
	}

	/// Attaches a supported file by absolute path, within the remaining budget.
	pub fn read(&mut self, path: &Path) -> Option<Attachment> {
		if !path.is_absolute() {
			return None;
		}
		let kind = FileType::from_path(path)?;
		if media_kind(kind).is_some() {
			return path
				.is_file()
				.then(|| Attachment::Media { path: path.to_owned(), kind });
		}
		let (data, kind) = self.picture(path, Format::from_file_type(kind)?)?;
		Some(Attachment::Image {
			data,
			mime: kind.mime().to_owned(),
			path: Some(path.to_owned()),
			preview: None,
		})
	}

	fn picture(&mut self, path: &Path, expected: Format) -> Option<(Vec<u8>, FileType)> {
		if self.pictures == 0 {
			return None;
		}
		let size = file_size(path)?;
		if size > MAX_BLOB as u64 {
			return None;
		}
		// Count even a non-picture read against the bounds. A file that grew
		// since stat is rejected rather than reading past the reserved size.
		self.bytes = self.bytes.checked_sub(size)?;
		self.pictures -= 1;
		let data = read_bounded(path, size, size)?;
		let format = Format::sniff(&data).or_else(|| {
			(expected.extension_only() && stencil_image::read_info(expected, &data).is_ok())
				.then_some(expected)
		})?;
		Some((data, format.file_type()))
	}
}

/// Splits a pasted or dropped path list into attachments and remaining text.
pub fn media_paths(text: &str, images: bool) -> Option<(Vec<Attachment>, String)> {
	let mut rest = text.trim();
	if !rest.starts_with(['/', '\\', '\'', '"']) && !drive(rest) {
		return None;
	}
	// Check that the whole edit is a path list before reading any pictures.
	let mut paths = Vec::new();
	while !rest.is_empty() {
		let (path, len) = word(rest, false)?;
		let raw = &rest[..len];
		if !Path::new(&path).is_absolute() && !Path::new(raw).is_absolute() {
			return None;
		}
		paths.push((path, raw));
		rest = rest[len..].trim_start();
	}
	let mut files = Vec::new();
	let mut other = Vec::new();
	let mut attachments = FileAttachments::new(images);
	for (path, raw) in paths {
		if let Some(file) = attachments.read(Path::new(&path)).or_else(|| {
			if path == raw {
				None
			} else {
				attachments.read(Path::new(raw))
			}
		}) {
			files.push(file);
		} else {
			other.push(raw);
		}
	}
	(!files.is_empty()).then(|| (files, other.join(" ")))
}

/// `word` as an existing absolute image file, trailing punctuation allowed.
fn file_path(word: &str) -> Option<(PathBuf, Format)> {
	let trimmed = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
	std::iter::once(word)
		.chain((trimmed != word).then_some(trimmed))
		.map(Path::new)
		.find_map(|path| {
			if !path.is_absolute() {
				return None;
			}
			let format = Format::from_file_type(FileType::from_path(path)?)?;
			path.is_file().then(|| (path.to_owned(), format))
		})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn image(block: &ContentBlock) -> Option<(&str, &str)> {
		match block {
			ContentBlock::Image(image) => Some((&image.data, &image.mime_type)),
			_ => None,
		}
	}

	#[test]
	fn a_picture_files_mime_follows_its_bytes_and_renamed_text_stays_text() {
		let dir = tempfile::tempdir().unwrap();
		let picture = dir.path().join("picture.jpg");
		let notes = format!("'{}'", dir.path().join("notes.png").display());
		stencil_image::write_png(&picture, 1, 1, &[Default::default()]).unwrap();
		fs::write(dir.path().join("notes.png"), "These are my notes.").unwrap();
		let (files, rest) = media_paths(&format!("{notes} '{}'", picture.display()), true).unwrap();
		assert_eq!(rest, notes);
		let caps = acp::PromptCapabilities::new().image(true);
		let prompt = build(&rest, dir.path(), files, &caps, ImageLimits::default());
		assert!(matches!(prompt.blocks.as_slice(),
			[ContentBlock::Text(text), ContentBlock::Image(image), ContentBlock::Text(source)]
			if text.text == rest && image.mime_type == "image/png" && source.text == picture.to_string_lossy()));
	}

	#[test]
	fn one_drop_leaves_pictures_over_the_total_byte_limit_as_paths() {
		let dir = tempfile::tempdir().unwrap();
		let [first, second, extra] = ["first.png", "second.png", "extra.png"].map(|name| {
			let path = dir.path().join(name);
			stencil_image::write_png(&path, 1, 1, &[Default::default()]).unwrap();
			path
		});
		for padded in [&first, &second] {
			fs::OpenOptions::new()
				.write(true)
				.open(padded)
				.unwrap()
				.set_len(MAX_BLOB as u64)
				.unwrap();
		}
		let extra = format!("'{}'", extra.display());
		let drop = format!("'{}' '{}' {extra}", first.display(), second.display());
		let (files, rest) = media_paths(&drop, true).unwrap();
		assert_eq!(rest, extra);
		assert!(matches!(files.as_slice(),
			[Attachment::Image { path: Some(a), .. }, Attachment::Image { path: Some(b), .. }]
			if *a == first && *b == second));
	}

	#[test]
	fn media_uses_native_audio_then_bounded_blobs_or_links() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		let video = root.join("clip 1.mp4");
		fs::write(&video, [0xff, 0]).unwrap();
		fs::write(root.join("voice.mp3"), b"ID3").unwrap();
		fs::write(root.join("brief.pdf"), b"%PDF").unwrap();
		fs::File::create(root.join("large.pdf"))
			.unwrap()
			.set_len(EMBED_MAX + 1)
			.unwrap();
		let text = "@voice.mp3 @brief.pdf @'clip 1.mp4' @large.pdf";
		let caps = acp::PromptCapabilities::new()
			.audio(true)
			.embedded_context(true);
		let prose = format!(
			r"Compare '{}' and {} with \@voice.mp3",
			video.display(),
			root.join("voice.mp3").display()
		);
		let plain = build(&prose, root, Vec::new(), &caps, ImageLimits::default());
		assert!(matches!(plain.blocks.as_slice(), [ContentBlock::Text(t)] if t.text == prose));
		let prompt = build(text, root, Vec::new(), &caps, ImageLimits::default());
		assert!(matches!(&prompt.blocks[1], ContentBlock::Audio(a)
			if a.mime_type == "audio/mpeg" && a.data == "SUQz"));
		for (block, mime, data) in [
			(&prompt.blocks[2], "application/pdf", "JVBERg=="),
			(&prompt.blocks[3], "video/mp4", "/wA="),
		] {
			assert!(matches!(block, ContentBlock::Resource(res)
				if matches!(&res.resource, EmbeddedResourceResource::BlobResourceContents(b)
					if b.mime_type.as_deref() == Some(mime) && b.blob == data)));
		}
		assert!(
			matches!(&prompt.blocks[4], ContentBlock::ResourceLink(link) if link.name == "large.pdf")
		);
		let links =
			build(text, root, Vec::new(), &acp::PromptCapabilities::new(), ImageLimits::default());
		assert_eq!(links.media.len(), 4);
		for (block, chip) in links.blocks[1..].iter().zip(&links.media) {
			let ContentBlock::ResourceLink(link) = block else {
				panic!("expected a link")
			};
			assert_eq!((&link.name, &link.uri, &link.mime_type), (&chip.name, &chip.uri, &chip.mime));
		}
		let blobs = build(
			"@voice.mp3",
			root,
			Vec::new(),
			&acp::PromptCapabilities::new().embedded_context(true),
			ImageLimits::default(),
		);
		assert!(matches!(&blobs.blocks[1], ContentBlock::Resource(res)
			if matches!(&res.resource, EmbeddedResourceResource::BlobResourceContents(b) if b.blob == "SUQz")));
	}

	#[cfg(windows)]
	#[test]
	fn mention_preserves_windows_directory_separators() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		fs::create_dir(root.join("dir")).unwrap();
		fs::write(root.join("dir/a.mp3"), b"audio").unwrap();
		fs::write(root.join("dira.mp3"), b"other").unwrap();
		let prompt = build(
			r"@dir\a.mp3",
			root,
			Vec::new(),
			&acp::PromptCapabilities::new(),
			ImageLimits::default(),
		);
		assert!(matches!(prompt.media.as_slice(), [file] if file.name == "dir/a.mp3"));
	}

	#[test]
	fn typed_image_paths_and_mentions_become_blocks() {
		let dir = tempfile::tempdir().unwrap();
		let root = fs::canonicalize(dir.path()).unwrap();
		fs::create_dir(root.join("my shots")).unwrap();
		let mut png = Vec::new();
		let mut jpeg = Vec::new();
		stencil_image::encode_png(1, 1, &[Default::default()], &mut png).unwrap();
		stencil_image::encode_jpeg(1, 1, &[Default::default()], 80, &mut jpeg).unwrap();
		fs::write(root.join("my shots/a b.png"), &png).unwrap();
		fs::write(root.join("c.JPG"), &jpeg).unwrap();
		fs::write(root.join("vector.svg"), b"<svg/>").unwrap();
		// One uncompressed grayscale pixel. Each IFD entry has one inline value.
		let mut tiff = b"II*\0\x08\0\0\0\x09\0".to_vec();
		for (tag, kind, value) in [
			(256u16, 3u16, 1u32),
			(257, 3, 1),
			(258, 3, 8),
			(259, 3, 1),
			(262, 3, 1),
			(273, 4, 122),
			(277, 3, 1),
			(278, 3, 1),
			(279, 4, 1),
		] {
			tiff.extend_from_slice(&tag.to_le_bytes());
			tiff.extend_from_slice(&kind.to_le_bytes());
			tiff.extend_from_slice(&1u32.to_le_bytes());
			tiff.extend_from_slice(&value.to_le_bytes());
		}
		tiff.extend_from_slice(&[0; 5]);
		fs::write(root.join("photo.tiff"), &tiff).unwrap();
		fs::create_dir(root.join("src")).unwrap();
		fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();
		let escaped = root
			.join("my shots/a b.png")
			.display()
			.to_string()
			.replace(' ', "\\ ");
		let quoted = format!("'{}'", root.join("c.JPG").display());
		let missing = root.join("gone.png").display().to_string();
		let text = format!(
			"don't look at {escaped} and \"{}\", {quoted}. {missing} '{}' '{}' @src/main.rs @nope.rs \
			 @../outside",
			root.join("c.JPG").display(),
			root.join("vector.svg").display(),
			root.join("photo.tiff").display()
		);
		let pasted = Attachment::new(b"gif".to_vec(), "image/gif".into());
		let caps = acp::PromptCapabilities::new().image(true);
		let prompt = build(&text, &root, vec![pasted.clone()], &caps, ImageLimits::default());

		let ContentBlock::Text(first) = &prompt.blocks[0] else {
			panic!("the text comes first: {:?}", prompt.blocks);
		};
		assert_eq!(first.text, text);
		let links: Vec<_> = prompt
			.blocks
			.iter()
			.filter_map(|b| match b {
				ContentBlock::ResourceLink(link) => Some((link.name.as_str(), link.uri.as_str())),
				_ => None,
			})
			.collect();
		let uri = format!("file://{}", root.join("src/main.rs").display());
		assert_eq!(links, [("src/main.rs", uri.as_str())]);
		let images: Vec<_> = prompt.blocks.iter().filter_map(image).collect();
		assert_eq!(images, [
			(STANDARD.encode(png).as_str(), "image/png"),
			(STANDARD.encode(jpeg).as_str(), "image/jpeg"),
			(STANDARD.encode(tiff).as_str(), "image/tiff"),
			(STANDARD.encode(b"gif").as_str(), "image/gif"),
		]);
		assert_eq!((prompt.images.len(), prompt.dropped), (4, 0));

		let without =
			build(&text, &root, vec![pasted], &acp::PromptCapabilities::new(), ImageLimits::default());
		assert_eq!(without.blocks.iter().filter_map(image).count(), 0);
		assert_eq!((without.images.len(), without.dropped), (0, 4));
	}

	#[test]
	fn mentions_embed_small_text_files_when_the_agent_takes_them() {
		let dir = tempfile::tempdir().unwrap();
		let root = fs::canonicalize(dir.path()).unwrap();
		fs::create_dir(root.join("src")).unwrap();
		fs::write(root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
		fs::write(root.join("big.txt"), "x".repeat(300 * 1024)).unwrap();
		fs::write(root.join("blob.bin"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
		let text = "see @src/lib.rs @big.txt @blob.bin @src";
		let url = |rel: &str| format!("file://{}", root.join(rel).display());

		let caps = acp::PromptCapabilities::new().embedded_context(true);
		let prompt = build(text, &root, Vec::new(), &caps, ImageLimits::default());
		assert!(matches!(&prompt.blocks[0], ContentBlock::Text(first) if first.text == text));
		let ContentBlock::Resource(embedded) = &prompt.blocks[1] else {
			panic!("the text file is embedded: {:?}", prompt.blocks);
		};
		let EmbeddedResourceResource::TextResourceContents(contents) = &embedded.resource else {
			panic!("as a text resource: {embedded:?}");
		};
		assert_eq!(
			(contents.uri.as_str(), contents.text.as_str(), contents.mime_type.as_deref()),
			(url("src/lib.rs").as_str(), "pub fn f() {}\n", Some("text/x-rust"))
		);
		assert_eq!(prompt.text_len(), text.len() + contents.text.len());
		let links: Vec<_> = prompt.blocks[2..]
			.iter()
			.map(|block| match block {
				ContentBlock::ResourceLink(link) => link.name.as_str(),
				other => panic!("big, binary and directory mentions stay links: {other:?}"),
			})
			.collect();
		assert_eq!(links, ["big.txt", "blob.bin", "src"]);

		let off =
			build(text, &root, Vec::new(), &acp::PromptCapabilities::new(), ImageLimits::default());
		assert!(
			off.blocks[1..]
				.iter()
				.all(|block| matches!(block, ContentBlock::ResourceLink(_)))
		);
		assert_eq!(off.blocks.len(), 5);
	}
}
