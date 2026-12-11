use rapidbot_nbt::Tag;
use rapidbot_protocol::{Direction, State};
use rapidbot_protocol::{Packet, RawPacket, packets::play::clientbound::SystemChat};

pub(crate) fn packet_line(
    state: State,
    direction: Direction,
    id: i32,
    body_len: usize,
    body: &[u8],
) -> Option<String> {
    if excluded(state, direction, id) {
        return None;
    }
    let fields = rapidbot_protocol::diagnostics::describe_packet(state, direction, id, body);
    packet_fields_line(state, direction, id, body_len, &fields)
}

fn excluded(state: State, direction: Direction, id: i32) -> bool {
    use rapidbot_protocol::ids::play::clientbound::{DISGUISED_CHAT, PLAYER_CHAT};
    state == State::Play
        && direction == Direction::Clientbound
        && matches!(id, PLAYER_CHAT | DISGUISED_CHAT)
}

pub(crate) fn packet_fields_line(
    state: State,
    direction: Direction,
    id: i32,
    body_len: usize,
    fields: &str,
) -> Option<String> {
    if excluded(state, direction, id) {
        return None;
    }
    let arrow = if direction == Direction::Clientbound {
        "수신"
    } else {
        "송신"
    };
    let name = state.packet_name(direction, id).unwrap_or("unknown");
    Some(format!(
        "[{arrow}] {state:?}/{name} (ID={id}, {body_len} B) | {fields}"
    ))
}

pub(crate) fn message(packet: &RawPacket) -> crate::Result<Option<String>> {
    // PlayerChat and DisguisedChat are deliberately excluded.
    if packet.id != SystemChat::ID {
        return Ok(None);
    }
    let chat = packet.decode::<SystemChat>()?;
    if chat.overlay {
        return Ok(None);
    }
    let mut text = String::new();
    plain(&chat.content, &mut text, 0);
    let mut chars = text.chars();
    let mut clean = String::new();
    while let Some(ch) = chars.next() {
        if ch == '§' {
            chars.next();
        } else if !ch.is_control() || ch == '\n' || ch == '\t' {
            clean.push(ch);
        }
    }
    Ok((!clean.trim().is_empty()).then_some(clean))
}

fn plain(tag: &Tag, out: &mut String, depth: usize) {
    if depth > 32 || out.len() >= 8192 {
        return;
    }
    match tag {
        Tag::String(text) => out.extend(text.chars().take(2048)),
        Tag::List(parts) => {
            for part in parts {
                plain(part, out, depth + 1);
            }
        }
        Tag::Compound(fields) => {
            if let Some(text) = fields.get("text") {
                plain(text, out, depth + 1);
            } else if let Some(key) = fields.get("translate") {
                // Without language assets, keep the translation key/fallback and all arguments visible.
                plain(fields.get("fallback").unwrap_or(key), out, depth + 1);
                if let Some(Tag::List(args)) = fields.get("with") {
                    for arg in args {
                        out.push(' ');
                        plain(arg, out, depth + 1);
                    }
                }
            }
            if let Some(extra) = fields.get("extra") {
                plain(extra, out, depth + 1);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rapidbot_buf::Encode;
    use rapidbot_nbt::Compound;

    #[test]
    fn packet_fields_and_decode_errors_never_include_player_chat() {
        let line = packet_line(
            State::Play,
            Direction::Clientbound,
            SystemChat::ID,
            1000,
            &[0xAB; 1000],
        )
        .unwrap();
        assert!(line.contains("1000 B"));
        assert!(line.contains("decode_error:"));
        for id in [
            rapidbot_protocol::ids::play::clientbound::PLAYER_CHAT,
            rapidbot_protocol::ids::play::clientbound::DISGUISED_CHAT,
        ] {
            assert!(packet_line(State::Play, Direction::Clientbound, id, 6, b"secret").is_none());
        }
        assert!(
            packet_line(
                State::Play,
                Direction::Serverbound,
                rapidbot_protocol::packets::play::serverbound::PlayerLoaded::ID,
                0,
                &[]
            )
            .unwrap()
            .contains("PlayerLoaded")
        );
    }

    #[test]
    fn system_response_preserves_text_and_excludes_overlay_and_player_chat() {
        let content = Tag::Compound(Compound(vec![
            ("text".into(), Tag::String("§a명령어 결과: ".into())),
            ("extra".into(), Tag::List(vec![Tag::String("완료".into())])),
        ]));
        let mut packet = RawPacket {
            id: SystemChat::ID,
            body: Vec::new(),
        };
        SystemChat {
            content: content.clone(),
            overlay: false,
        }
        .encode(&mut packet.body);
        assert_eq!(
            message(&packet).unwrap().as_deref(),
            Some("명령어 결과: 완료")
        );
        packet.body.clear();
        SystemChat {
            content,
            overlay: true,
        }
        .encode(&mut packet.body);
        assert_eq!(message(&packet).unwrap(), None);
        packet.id = rapidbot_protocol::ids::play::clientbound::PLAYER_CHAT;
        assert_eq!(message(&packet).unwrap(), None);
        packet.id = rapidbot_protocol::ids::play::clientbound::DISGUISED_CHAT;
        assert_eq!(message(&packet).unwrap(), None);
    }
}
