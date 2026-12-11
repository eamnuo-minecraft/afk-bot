// Packet decoders used for human-readable diagnostics. Keep lists aligned with packets/.
use crate::{Direction, Packet, State};
use std::fmt::{self, Write};

pub fn describe_packet(state: State, direction: Direction, id: i32, body: &[u8]) -> String {
    macro_rules! decode {
        ($module:path; $($ty:ident),* $(,)?) => {{
            use $module as packets;
            match id {
                $(<packets::$ty as Packet>::ID => describe::<packets::$ty>(body),)*
                _ => format!("fields: unavailable (decoder not defined), body_bytes: {}", body.len()),
            }
        }};
    }
    match (state, direction) {
        (State::Play, Direction::Clientbound) => {
            decode!(crate::packets::play::clientbound; BundleDelimiter, Login, Respawn, PlayerPosition, PlayerRotation, GameEvent, LevelChunkWithLight, ForgetLevelChunk, ChunkBatchStart, ChunkBatchFinished, SetChunkCacheCenter, StartConfiguration, BlockEntityData, BlockUpdate, BlockChangedAck, SectionBlocksUpdate, UpdateAttributes, PlayerAbilities, InitializeBorder, SetBorderCenter, SetBorderLerpSize, SetBorderSize, SetBorderWarningDelay, SetBorderWarningDistance, SetHealth, Cooldown, UpdateTags, SetEntityMotion, SetPassengers, MoveVehicle, PlayerLookAt, Explode, SetHeldSlot, ContainerSetData, TickingState, TickingStep, OpenScreen, SystemChat, HurtAnimation, DamageEvent, CookieRequest, CustomPayload, Disconnect, KeepAlive, Ping, ResourcePackPop, ResourcePackPush, StoreCookie, Transfer)
        }
        (State::Play, Direction::Serverbound) => {
            decode!(crate::packets::play::serverbound; AcceptTeleportation, MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MoveVehicle, MovePlayerStatusOnly, PlayerInput, PlayerLoaded, ClientTickEnd, ChunkBatchReceived, PlayerAbilities, PlayerCommand, Chat, ChatCommand, ChatCommandSigned, ChatAck, PlayerAction, Attack, Interact, Punch, UseItemOn, UseItem, SetCarriedItem, ContainerClose, ClickContainer, ClickContainerButton, ChatSessionUpdate, ClientCommand, ConfigurationAcknowledged, ClientInformation, CookieResponse, CustomPayload, KeepAlive, Pong, ResourcePack)
        }
        (State::Configuration, Direction::Clientbound) => {
            decode!(crate::packets::configuration::clientbound; FinishConfiguration, ResetChat, RegistryData, UpdateEnabledFeatures, UpdateTags, SelectKnownPacks, CodeOfConduct, CookieRequest, CustomPayload, Disconnect, KeepAlive, Ping, ResourcePackPop, ResourcePackPush, StoreCookie, Transfer)
        }
        (State::Configuration, Direction::Serverbound) => {
            decode!(crate::packets::configuration::serverbound; FinishConfiguration, SelectKnownPacks, AcceptCodeOfConduct, ClientInformation, CookieResponse, CustomPayload, KeepAlive, Pong, ResourcePack)
        }
        _ => format!(
            "fields: unavailable (state not logged), body_bytes: {}",
            body.len()
        ),
    }
}

fn describe<P: Packet + fmt::Debug>(body: &[u8]) -> String {
    match P::from_body(body) {
        Ok(packet) => bounded_debug(&packet),
        Err(error) => format!("decode_error: {error}, body_bytes: {}", body.len()),
    }
}

// Stop Debug formatting as soon as the display budget is reached.
fn bounded_debug(value: &impl fmt::Debug) -> String {
    struct Limited {
        text: String,
        remaining: usize,
    }
    impl Write for Limited {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            for ch in text.chars() {
                if self.remaining == 0 {
                    return Err(fmt::Error);
                }
                self.text.push(ch);
                self.remaining -= 1;
            }
            Ok(())
        }
    }
    let mut output = Limited {
        text: String::new(),
        remaining: 1500,
    };
    if write!(&mut output, "{value:?}").is_err() {
        output.text.push_str(" … (생략)");
    }
    output.text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::{configuration, play};

    fn fields<P: Packet>(packet: &P) -> String {
        let mut body = Vec::new();
        packet.encode(&mut body);
        describe_packet(P::STATE, P::DIRECTION, P::ID, &body)
    }

    #[test]
    fn decodes_fields_in_both_directions_and_states() {
        assert_eq!(
            fields(&play::clientbound::KeepAlive { id: -123 }),
            "KeepAlive { id: -123 }"
        );
        assert_eq!(
            fields(&configuration::serverbound::Pong { id: 42 }),
            "Pong { id: 42 }"
        );
        assert_eq!(
            fields(&play::serverbound::ChatCommand {
                command: "afk".into()
            }),
            "ChatCommand { command: \"afk\" }"
        );
        let message = "긴 서버 안내".repeat(20);
        let result = fields(&play::clientbound::SystemChat {
            content: rapidbot_nbt::Tag::String(message.clone()),
            overlay: false,
        });
        assert!(
            result.contains(&message),
            "decode full bodies beyond the previous 64-byte preview"
        );
        assert!(result.contains("content:"));
        assert!(result.contains("overlay: false"));
    }

    #[test]
    fn malformed_unknown_and_large_fields_have_bounded_readable_output() {
        let malformed = describe_packet(
            State::Play,
            Direction::Clientbound,
            play::clientbound::KeepAlive::ID,
            &[1],
        );
        assert!(malformed.contains("decode_error:"));
        let unknown = describe_packet(State::Play, Direction::Clientbound, i32::MAX, &[0; 7]);
        assert!(unknown.contains("decoder not defined"));
        assert!(unknown.contains("body_bytes: 7"));
        let long = fields(&play::clientbound::SystemChat {
            content: rapidbot_nbt::Tag::String("한글".repeat(10000)),
            overlay: false,
        });
        assert!(long.chars().count() < 1520);
        assert!(long.ends_with("… (생략)"));
    }
}
