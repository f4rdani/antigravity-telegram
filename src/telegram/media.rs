use crate::acp::protocol::{ContentBlock, EmbeddedResource};
use crate::error::AppError;
use crate::security::{safe_join_under, sanitize_filename};
use crate::storage::Storage;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{Message, MessageOrigin, PhotoSize};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct PreparedTurnInput {
    pub prompt_blocks: Vec<ContentBlock>,
    pub plain_text: String,
    pub media_summary: String,
    pub saved_files: Vec<String>,
}

pub async fn extract_batch_context(
    messages: &[Message],
    storage: &Storage,
    tg: &dyn TelegramApi,
    cwd: &Path,
    upload_dir: &str,
    max_upload_mb: u64,
) -> Result<PreparedTurnInput, AppError> {
    let upload_root = safe_join_under(cwd, upload_dir)?;
    tokio::fs::create_dir_all(&upload_root).await?;

    let max_bytes = (max_upload_mb.max(1) as usize) * 1024 * 1024;
    let mut text_sections = Vec::new();
    let mut extra_blocks: Vec<ContentBlock> = Vec::new();
    let mut saved_files = Vec::new();
    let mut media_labels = Vec::new();

    for (idx, msg) in messages.iter().enumerate() {
        let mut prefix_lines = Vec::new();

        if let Some(fwd) = format_forward_origin(msg) {
            prefix_lines.push(fwd);
        }

        if let Some(reply) = &msg.reply_to_message {
            let mut reply_ctx =
                format_reply_context(reply, msg.quote.as_ref().map(|q| q.text.as_str()));
            if let Ok(Some(stored)) = storage.get_message(msg.chat.id, reply.message_id)
                && !stored.file_paths.is_empty()
            {
                reply_ctx.push_str(&format!(
                    "\n[Referenced message attached files: {}]",
                    stored.file_paths.join(", ")
                ));
            }
            prefix_lines.push(reply_ctx);
        } else if let Some(ext) = &msg.external_reply {
            prefix_lines.push(format_external_reply(
                ext,
                msg.quote.as_ref().map(|q| q.text.as_str()),
            ));
        } else if let Some(quote) = &msg.quote
            && !quote.text.trim().is_empty()
        {
            prefix_lines.push(format!("[Quoted text: \"{}\"]", quote.text.trim()));
        }

        let body = msg.text_or_caption().trim();
        if !body.is_empty() {
            prefix_lines.push(body.to_owned());
        }

        if let Some(photos) = &msg.photo
            && let Some(best) = photos
                .iter()
                .max_by_key(|p| p.width as u64 * p.height as u64)
        {
            let file_info = tg.get_file(&best.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let mime = detect_image_mime(&bytes, "image/jpeg");
                let ext = mime_to_ext(mime);
                let rel_name = format!("photo_{}_{}.{}", msg.message_id, idx, ext);
                let dst = safe_join_under(&upload_root, &rel_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("photo:{rel_name}"));
                prefix_lines.push(format!("[Attached image saved at: {dst_str}]"));
                extra_blocks.push(ContentBlock::Image {
                    data: STANDARD.encode(&bytes),
                    mime_type: mime.to_owned(),
                });
            }
        }

        if let Some(doc) = &msg.document {
            let raw_name = doc.file_name.as_deref().unwrap_or("document.bin");
            let clean_name = format!("{}_{}", msg.message_id, sanitize_filename(raw_name));
            let file_info = tg.get_file(&doc.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                let mime = doc
                    .mime_type
                    .as_deref()
                    .unwrap_or("application/octet-stream");
                media_labels.push(format!("doc:{clean_name}"));
                prefix_lines.push(format!(
                    "[Attached file '{clean_name}' ({mime}, {} bytes) saved at: {dst_str}]",
                    bytes.len()
                ));
                if mime.starts_with("image/") {
                    let img_mime = detect_image_mime(&bytes, mime);
                    extra_blocks.push(ContentBlock::Image {
                        data: STANDARD.encode(&bytes),
                        mime_type: img_mime.to_owned(),
                    });
                } else if bytes.len() <= 131_072
                    && let Ok(text_body) = std::str::from_utf8(&bytes)
                {
                    extra_blocks.push(ContentBlock::Resource {
                        resource: EmbeddedResource {
                            uri: format!("file://{dst_str}"),
                            mime_type: Some(mime.to_owned()),
                            text: text_body.to_owned(),
                        },
                    });
                }
            }
        }

        if let Some(voice) = &msg.voice {
            let file_info = tg.get_file(&voice.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let clean_name = format!("voice_{}.ogg", msg.message_id);
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("voice:{clean_name}"));
                prefix_lines.push(format!(
                    "[Attached voice note ({}s) saved at: {dst_str}]",
                    voice.duration
                ));
            }
        }

        if let Some(audio) = &msg.audio {
            let raw_name = audio.file_name.as_deref().unwrap_or("audio.mp3");
            let clean_name = format!("{}_{}", msg.message_id, sanitize_filename(raw_name));
            let file_info = tg.get_file(&audio.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("audio:{clean_name}"));
                prefix_lines.push(format!(
                    "[Attached audio '{}' ({}s) saved at: {dst_str}]",
                    audio.title.as_deref().unwrap_or(&clean_name),
                    audio.duration
                ));
            }
        }

        if let Some(video) = &msg.video {
            let raw_name = video.file_name.as_deref().unwrap_or("video.mp4");
            let clean_name = format!("{}_{}", msg.message_id, sanitize_filename(raw_name));
            let file_info = tg.get_file(&video.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("video:{clean_name}"));
                prefix_lines.push(format!(
                    "[Attached video ({}x{}, {}s) saved at: {dst_str}]",
                    video.width, video.height, video.duration
                ));
            }
            attach_thumbnail_image(tg, video.thumbnail.as_ref(), max_bytes, &mut extra_blocks)
                .await;
        }

        if let Some(vnote) = &msg.video_note {
            let file_info = tg.get_file(&vnote.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let clean_name = format!("videonote_{}.mp4", msg.message_id);
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("video_note:{clean_name}"));
                prefix_lines.push(format!(
                    "[Attached video note ({}s) saved at: {dst_str}]",
                    vnote.duration
                ));
            }
            attach_thumbnail_image(tg, vnote.thumbnail.as_ref(), max_bytes, &mut extra_blocks)
                .await;
        }

        if let Some(anim) = &msg.animation {
            let raw_name = anim.file_name.as_deref().unwrap_or("animation.mp4");
            let clean_name = format!("{}_{}", msg.message_id, sanitize_filename(raw_name));
            let file_info = tg.get_file(&anim.file_id).await?;
            if let Some(fp) = &file_info.file_path {
                let bytes = tg.download_file(fp, max_bytes).await?;
                let dst = safe_join_under(&upload_root, &clean_name)?;
                tokio::fs::write(&dst, &bytes).await?;
                let dst_str = dst.to_string_lossy().into_owned();
                saved_files.push(dst_str.clone());
                media_labels.push(format!("animation:{clean_name}"));
                prefix_lines.push(format!("[Attached animation/GIF saved at: {dst_str}]"));
            }
            attach_thumbnail_image(tg, anim.thumbnail.as_ref(), max_bytes, &mut extra_blocks).await;
        }

        if let Some(sticker) = &msg.sticker {
            let emoji = sticker.emoji.as_deref().unwrap_or("🏷");
            let set = sticker.set_name.as_deref().unwrap_or("unknown");
            media_labels.push(format!("sticker:{emoji}"));
            if !sticker.is_animated
                && !sticker.is_video
                && let Ok(info) = tg.get_file(&sticker.file_id).await
                && let Some(fp) = &info.file_path
                && let Ok(bytes) = tg.download_file(fp, max_bytes).await
            {
                let mime = detect_image_mime(&bytes, "image/webp");
                let clean_name = format!("sticker_{}.{}", msg.message_id, mime_to_ext(mime));
                if let Ok(dst) = safe_join_under(&upload_root, &clean_name) {
                    let _ = tokio::fs::write(&dst, &bytes).await;
                    saved_files.push(dst.to_string_lossy().into_owned());
                }
                extra_blocks.push(ContentBlock::Image {
                    data: STANDARD.encode(&bytes),
                    mime_type: mime.to_owned(),
                });
            }
            prefix_lines.push(format!("[Sticker: {emoji} (set: {set})]"));
        }

        if let Some(venue) = &msg.venue {
            prefix_lines.push(format!(
                "[Venue: {} — {} (lat: {}, lon: {})]",
                venue.title, venue.address, venue.location.latitude, venue.location.longitude
            ));
        } else if let Some(loc) = &msg.location {
            prefix_lines.push(format!(
                "[Location: lat {}, lon {}]",
                loc.latitude, loc.longitude
            ));
        }

        if let Some(contact) = &msg.contact {
            let full = match &contact.last_name {
                Some(l) => format!("{} {l}", contact.first_name),
                None => contact.first_name.clone(),
            };
            prefix_lines.push(format!(
                "[Shared Contact: {} ({})]",
                full.trim(),
                contact.phone_number
            ));
        }

        if let Some(poll) = &msg.poll {
            let opts: Vec<String> = poll
                .options
                .iter()
                .map(|o| format!("{} ({})", o.text, o.voter_count))
                .collect();
            prefix_lines.push(format!(
                "[Poll: {} | Options: {}]",
                poll.question,
                opts.join(", ")
            ));
        }

        if !prefix_lines.is_empty() {
            text_sections.push(prefix_lines.join("\n"));
        }
    }

    let combined_text = text_sections.join("\n\n");
    let mut prompt_blocks = Vec::new();
    if !combined_text.is_empty() {
        prompt_blocks.push(ContentBlock::Text {
            text: combined_text.clone(),
        });
    } else if !extra_blocks.is_empty() {
        prompt_blocks.push(ContentBlock::Text {
            text: "Please inspect the attached media/files.".to_owned(),
        });
    }
    prompt_blocks.extend(extra_blocks);

    Ok(PreparedTurnInput {
        prompt_blocks,
        plain_text: combined_text,
        media_summary: media_labels.join(", "),
        saved_files,
    })
}

async fn attach_thumbnail_image(
    tg: &dyn TelegramApi,
    thumb: Option<&PhotoSize>,
    max_bytes: usize,
    extra_blocks: &mut Vec<ContentBlock>,
) {
    if let Some(thumb) = thumb
        && let Ok(tinfo) = tg.get_file(&thumb.file_id).await
        && let Some(tfp) = &tinfo.file_path
        && let Ok(tbytes) = tg.download_file(tfp, max_bytes).await
    {
        extra_blocks.push(ContentBlock::Image {
            data: STANDARD.encode(&tbytes),
            mime_type: detect_image_mime(&tbytes, "image/jpeg").to_owned(),
        });
    }
}

fn format_origin_label(origin: &MessageOrigin) -> String {
    match origin {
        MessageOrigin::User { sender_user, .. } => {
            format!("user: {}", sender_user.display_name())
        }
        MessageOrigin::HiddenUser {
            sender_user_name, ..
        } => sender_user_name.clone(),
        MessageOrigin::Chat {
            sender_chat,
            author_signature,
            ..
        } => {
            let title = sender_chat.title.as_deref().unwrap_or("Chat");
            match author_signature {
                Some(sig) => format!("chat '{title}' ({sig})"),
                None => format!("chat '{title}'"),
            }
        }
        MessageOrigin::Channel {
            chat,
            message_id,
            author_signature,
            ..
        } => {
            let title = chat.title.as_deref().unwrap_or("Channel");
            match author_signature {
                Some(sig) => format!("channel '{title}' #{message_id} ({sig})"),
                None => format!("channel '{title}' #{message_id}"),
            }
        }
        MessageOrigin::Unknown => "unknown origin".to_owned(),
    }
}

fn format_external_reply(
    ext: &crate::telegram::types::ExternalReplyInfo,
    quote: Option<&str>,
) -> String {
    let source = ext
        .origin
        .as_ref()
        .map(format_origin_label)
        .or_else(|| {
            ext.chat
                .as_ref()
                .map(|c| format!("chat '{}'", c.title.as_deref().unwrap_or("Chat")))
        })
        .unwrap_or_else(|| "external chat".to_owned());
    let id_suffix = ext
        .message_id
        .map(|id| format!(" #{id}"))
        .unwrap_or_default();
    match quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!("[External reply ({source}{id_suffix}) | Quoted snippet: \"{q}\"]"),
        None => format!("[External reply ({source}{id_suffix})]"),
    }
}

fn format_forward_origin(msg: &Message) -> Option<String> {
    if let Some(origin) = &msg.forward_origin {
        if matches!(origin, MessageOrigin::Unknown) {
            return Some("[Forwarded message]".to_owned());
        }
        return Some(format!("[Forwarded from {}]", format_origin_label(origin)));
    }
    if let Some(u) = &msg.forward_from {
        return Some(format!("[Forwarded from user: {}]", u.display_name()));
    }
    if let Some(c) = &msg.forward_from_chat {
        return Some(format!(
            "[Forwarded from chat: {}]",
            c.title.as_deref().unwrap_or("Chat")
        ));
    }
    if let Some(name) = &msg.forward_sender_name {
        return Some(format!("[Forwarded from: {name}]"));
    }
    None
}

fn format_reply_context(reply: &Message, quote: Option<&str>) -> String {
    let author = reply
        .from
        .as_ref()
        .map(crate::telegram::types::User::display_name)
        .unwrap_or_else(|| "User".to_owned());
    let excerpt = truncate_chars(reply.text_or_caption().trim(), 400);
    match quote.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => format!(
            "[Replying to #{id} ({author}): \"{excerpt}\" | Quoted snippet: \"{q}\"]",
            id = reply.message_id
        ),
        None if !excerpt.is_empty() => format!(
            "[Replying to #{id} ({author}): \"{excerpt}\"]",
            id = reply.message_id
        ),
        None => format!("[Replying to #{id} ({author})]", id = reply.message_id),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn detect_image_mime<'a>(bytes: &[u8], fallback: &'a str) -> &'a str {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else {
        fallback
    }
}

fn mime_to_ext(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "jpg",
    }
}
