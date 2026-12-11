//! Play state: the common packets plus gameplay packets, added as the client
//! learns to handle them.

use rapidbot_buf::{Decode, Encode, Identifier};

super::common::common_packets!(play);

/// `Vec3.STREAM_CODEC`: three doubles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Encode, Decode)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// `PositionMoveRotation.STREAM_CODEC`.
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct PositionMoveRotation {
    pub position: Vec3,
    pub delta_movement: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
}

/// `PositionAndRotation.STREAM_CODEC`: position, yaw and pitch, without the
/// movement delta `PositionMoveRotation` carries.
#[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
pub struct PositionAndRotation {
    pub position: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
}

/// `Relative` bit flags (`Relative.SET_STREAM_CODEC`, an int).
pub mod relative {
    pub const X: i32 = 1 << 0;
    pub const Y: i32 = 1 << 1;
    pub const Z: i32 = 1 << 2;
    pub const Y_ROT: i32 = 1 << 3;
    pub const X_ROT: i32 = 1 << 4;
    pub const DELTA_X: i32 = 1 << 5;
    pub const DELTA_Y: i32 = 1 << 6;
    pub const DELTA_Z: i32 = 1 << 7;
    pub const ROTATE_DELTA: i32 = 1 << 8;
}

/// `GameType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
pub enum GameType {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

/// `GameType.OPTIONAL_STREAM_CODEC`: VarInt id + 1, with 0 meaning empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionalGameType(pub Option<GameType>);

impl Encode for OptionalGameType {
    fn encode(&self, buf: &mut Vec<u8>) {
        let v = self.0.map_or(0, |g| g as i32 + 1);
        rapidbot_buf::VarInt(v).encode(buf);
    }
}

impl Decode for OptionalGameType {
    fn decode(buf: &mut &[u8]) -> Result<Self, rapidbot_buf::DecodeError> {
        let v = rapidbot_buf::VarInt::decode(buf)?.0;
        if v == 0 {
            return Ok(Self(None));
        }
        if !(1..=4).contains(&v) {
            return Err(rapidbot_buf::DecodeError::InvalidDiscriminant {
                ty: "optional game type",
                value: v,
            });
        }
        let mut id: &[u8] = &[(v - 1) as u8];
        GameType::decode(&mut id).map(|g| Self(Some(g)))
    }
}

/// `GlobalPos`: dimension plus packed `BlockPos`.
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct GlobalPos {
    pub dimension: Identifier,
    pub pos: i64,
}

/// `CommonPlayerSpawnInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
pub struct CommonPlayerSpawnInfo {
    /// Registry ID in `minecraft:dimension_type`.
    #[var]
    pub dimension_type: i32,
    pub dimension: Identifier,
    pub seed: i64,
    pub game_type: GameType,
    pub previous_game_type: OptionalGameType,
    pub is_debug: bool,
    pub is_flat: bool,
    pub last_death_location: Option<GlobalPos>,
    #[var]
    pub portal_cooldown: i32,
    #[var]
    pub sea_level: i32,
}

/// `Input`: movement keys as bit flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Input {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub shift: bool,
    pub sprint: bool,
}

impl Encode for Input {
    fn encode(&self, buf: &mut Vec<u8>) {
        let flags = self.forward as u8
            | (self.backward as u8) << 1
            | (self.left as u8) << 2
            | (self.right as u8) << 3
            | (self.jump as u8) << 4
            | (self.shift as u8) << 5
            | (self.sprint as u8) << 6;
        buf.push(flags);
    }
}

impl Decode for Input {
    fn decode(buf: &mut &[u8]) -> Result<Self, rapidbot_buf::DecodeError> {
        let f = u8::decode(buf)?;
        Ok(Self {
            forward: f & 1 != 0,
            backward: f & 2 != 0,
            left: f & 4 != 0,
            right: f & 8 != 0,
            jump: f & 16 != 0,
            shift: f & 32 != 0,
            sprint: f & 64 != 0,
        })
    }
}

/// `LpVec3`: a vector packed into 6 bytes (15 bits per axis) plus a scale,
/// used for entity velocities.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LpVec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl LpVec3 {
    fn pack(v: f64) -> i64 {
        // Math.round: floor(x + 0.5).
        ((v * 0.5 + 0.5) * 32766.0 + 0.5).floor() as i64
    }

    fn unpack(v: i64) -> f64 {
        ((v & 32767) as f64).min(32766.0) * 2.0 / 32766.0 - 1.0
    }
}

impl Encode for LpVec3 {
    fn encode(&self, buf: &mut Vec<u8>) {
        let sanitize = |v: f64| {
            if v.is_nan() {
                0.0
            } else {
                v.clamp(-1.7179869183e10, 1.7179869183e10)
            }
        };
        let (x, y, z) = (sanitize(self.x), sanitize(self.y), sanitize(self.z));
        let length = x.abs().max(y.abs()).max(z.abs());
        if length < 3.051944088384301e-5 {
            buf.push(0);
            return;
        }
        let scale = length.ceil() as i64;
        let partial = (scale & 3) != scale;
        let markers = if partial { scale & 3 | 4 } else { scale };
        let s = scale as f64;
        let buffer =
            markers | Self::pack(x / s) << 3 | Self::pack(y / s) << 18 | Self::pack(z / s) << 33;
        buf.push(buffer as u8);
        buf.push((buffer >> 8) as u8);
        ((buffer >> 16) as i32).encode(buf);
        if partial {
            rapidbot_buf::VarInt((scale >> 2) as i32).encode(buf);
        }
    }
}

impl Decode for LpVec3 {
    fn decode(buf: &mut &[u8]) -> Result<Self, rapidbot_buf::DecodeError> {
        let lowest = u8::decode(buf)? as i64;
        if lowest == 0 {
            return Ok(Self::default());
        }
        let middle = u8::decode(buf)? as i64;
        let highest = u32::decode(buf)? as i64;
        let buffer = highest << 16 | middle << 8 | lowest;
        let mut scale = lowest & 3;
        if lowest & 4 == 4 {
            scale |= (rapidbot_buf::VarInt::decode(buf)?.0 as u32 as i64) << 2;
        }
        let s = scale as f64;
        Ok(Self {
            x: Self::unpack(buffer >> 3) * s,
            y: Self::unpack(buffer >> 18) * s,
            z: Self::unpack(buffer >> 33) * s,
        })
    }
}

/// `ServerboundMovePlayerPacket.packFlags`.
pub fn move_flags(on_ground: bool, horizontal_collision: bool) -> u8 {
    on_ground as u8 | (horizontal_collision as u8) << 1
}

pub mod clientbound {
    pub use super::common_clientbound::*;
    use rapidbot_buf::{Decode, Encode, Identifier, RemainingBytes};

    use super::{CommonPlayerSpawnInfo, PositionMoveRotation};
    use crate::packets::packet;

    /// `ClientboundBundleDelimiterPacket`: packets between two delimiters are
    /// handled together on the main thread.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct BundleDelimiter;
    packet!(BundleDelimiter, play, clientbound, BUNDLE_DELIMITER);

    /// `ClientboundLoginPacket`.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct Login {
        pub player_id: i32,
        pub hardcore: bool,
        pub levels: Vec<Identifier>,
        #[var]
        pub max_players: i32,
        #[var]
        pub chunk_radius: i32,
        #[var]
        pub simulation_distance: i32,
        pub reduced_debug_info: bool,
        pub show_death_screen: bool,
        pub do_limited_crafting: bool,
        pub spawn: CommonPlayerSpawnInfo,
        pub online_mode: bool,
        pub enforces_secure_chat: bool,
    }
    packet!(Login, play, clientbound, LOGIN);

    /// `ClientboundRespawnPacket`.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct Respawn {
        pub spawn: CommonPlayerSpawnInfo,
        pub data_to_keep: u8,
    }
    packet!(Respawn, play, clientbound, RESPAWN);

    /// `ClientboundPlayerPositionPacket`: a teleport the client must confirm.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct PlayerPosition {
        #[var]
        pub id: i32,
        pub change: PositionMoveRotation,
        /// [`super::relative`] flags.
        pub relatives: i32,
    }
    packet!(PlayerPosition, play, clientbound, PLAYER_POSITION);

    /// `ClientboundPlayerRotationPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct PlayerRotation {
        pub y_rot: f32,
        pub relative_y: bool,
        pub x_rot: f32,
        pub relative_x: bool,
    }
    packet!(PlayerRotation, play, clientbound, PLAYER_ROTATION);

    /// `ClientboundGameEventPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct GameEvent {
        pub event: u8,
        pub param: f32,
    }
    packet!(GameEvent, play, clientbound, GAME_EVENT);

    impl GameEvent {
        /// `ClientboundGameEventPacket`'s event types, in the order vanilla
        /// declares them.
        pub const NO_RESPAWN_BLOCK_AVAILABLE: u8 = 0;
        pub const START_RAINING: u8 = 1;
        pub const STOP_RAINING: u8 = 2;
        pub const CHANGE_GAME_MODE: u8 = 3;
        pub const WIN_GAME: u8 = 4;
        pub const DEMO_EVENT: u8 = 5;
        pub const PLAY_ARROW_HIT_SOUND: u8 = 6;
        pub const RAIN_LEVEL_CHANGE: u8 = 7;
        pub const THUNDER_LEVEL_CHANGE: u8 = 8;
        pub const PUFFER_FISH_STING: u8 = 9;
        pub const GUARDIAN_ELDER_EFFECT: u8 = 10;
        pub const IMMEDIATE_RESPAWN: u8 = 11;
        pub const LIMITED_CRAFTING: u8 = 12;
        pub const LEVEL_CHUNKS_LOAD_START: u8 = 13;
    }

    /// `ClientboundLevelChunkWithLightPacket`. Only the position is decoded
    /// for now.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct LevelChunkWithLight {
        pub x: i32,
        pub z: i32,
        pub data: RemainingBytes,
    }
    packet!(
        LevelChunkWithLight,
        play,
        clientbound,
        LEVEL_CHUNK_WITH_LIGHT
    );

    /// `ClientboundForgetLevelChunkPacket`: `ChunkPos.pack`, x in the low 32
    /// bits and z in the high.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ForgetLevelChunk {
        pub pos: i64,
    }
    packet!(ForgetLevelChunk, play, clientbound, FORGET_LEVEL_CHUNK);

    impl ForgetLevelChunk {
        pub fn x(&self) -> i32 {
            self.pos as i32
        }

        pub fn z(&self) -> i32 {
            (self.pos >> 32) as i32
        }
    }

    /// `ClientboundChunkBatchStartPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ChunkBatchStart;
    packet!(ChunkBatchStart, play, clientbound, CHUNK_BATCH_START);

    /// `ClientboundChunkBatchFinishedPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ChunkBatchFinished {
        #[var]
        pub batch_size: i32,
    }
    packet!(ChunkBatchFinished, play, clientbound, CHUNK_BATCH_FINISHED);

    /// `ClientboundSetChunkCacheCenterPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct SetChunkCacheCenter {
        #[var]
        pub x: i32,
        #[var]
        pub z: i32,
    }
    packet!(
        SetChunkCacheCenter,
        play,
        clientbound,
        SET_CHUNK_CACHE_CENTER
    );

    /// `ClientboundStartConfigurationPacket`: go back to configuration.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct StartConfiguration;
    packet!(StartConfiguration, play, clientbound, START_CONFIGURATION);

    /// `ClientboundBlockEntityDataPacket`: packed `BlockPos`, the block
    /// entity type's registry ID, and its update tag.
    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct BlockEntityData {
        pub pos: i64,
        #[var]
        pub type_id: i32,
        pub tag: rapidbot_nbt::Compound,
    }
    packet!(BlockEntityData, play, clientbound, BLOCK_ENTITY_DATA);

    /// `ClientboundBlockUpdatePacket`: packed `BlockPos` and a block state ID.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct BlockUpdate {
        pub pos: i64,
        #[var]
        pub state: i32,
    }
    packet!(BlockUpdate, play, clientbound, BLOCK_UPDATE);

    /// `ClientboundBlockChangedAckPacket`: predicted block changes up to
    /// this sequence number have been processed.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct BlockChangedAck {
        #[var]
        pub sequence: i32,
    }
    packet!(BlockChangedAck, play, clientbound, BLOCK_CHANGED_ACK);

    /// `ClientboundSectionBlocksUpdatePacket`: packed `SectionPos`, then per
    /// block `state << 12 | x << 8 | z << 4 | y`.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct SectionBlocksUpdate {
        pub section: i64,
        pub updates: Vec<rapidbot_buf::VarLong>,
    }
    packet!(
        SectionBlocksUpdate,
        play,
        clientbound,
        SECTION_BLOCKS_UPDATE
    );

    /// `ClientboundUpdateAttributesPacket`.
    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct UpdateAttributes {
        #[var]
        pub entity_id: i32,
        pub attributes: Vec<AttributeSnapshot>,
    }
    packet!(UpdateAttributes, play, clientbound, UPDATE_ATTRIBUTES);

    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct AttributeSnapshot {
        /// ID in the built-in `minecraft:attribute` registry.
        #[var]
        pub attribute: i32,
        pub base: f64,
        pub modifiers: Vec<AttributeModifier>,
    }

    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct AttributeModifier {
        pub id: Identifier,
        pub amount: f64,
        /// `AttributeModifier.Operation` ordinal.
        #[var]
        pub operation: i32,
    }

    /// `ClientboundPlayerAbilitiesPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct PlayerAbilities {
        /// 1 invulnerable, 2 flying, 4 can fly, 8 instabuild.
        pub flags: u8,
        pub flying_speed: f32,
        pub walking_speed: f32,
    }
    packet!(PlayerAbilities, play, clientbound, PLAYER_ABILITIES);

    /// `ClientboundInitializeBorderPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct InitializeBorder {
        pub center_x: f64,
        pub center_z: f64,
        pub old_size: f64,
        pub new_size: f64,
        pub lerp_time: rapidbot_buf::VarLong,
        #[var]
        pub absolute_max_size: i32,
        #[var]
        pub warning_blocks: i32,
        #[var]
        pub warning_time: i32,
    }
    packet!(InitializeBorder, play, clientbound, INITIALIZE_BORDER);

    /// `ClientboundSetBorderCenterPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct SetBorderCenter {
        pub center_x: f64,
        pub center_z: f64,
    }
    packet!(SetBorderCenter, play, clientbound, SET_BORDER_CENTER);

    /// `ClientboundSetBorderLerpSizePacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct SetBorderLerpSize {
        pub old_size: f64,
        pub new_size: f64,
        pub lerp_time: rapidbot_buf::VarLong,
    }
    packet!(SetBorderLerpSize, play, clientbound, SET_BORDER_LERP_SIZE);

    /// `ClientboundSetBorderSizePacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct SetBorderSize {
        pub size: f64,
    }
    packet!(SetBorderSize, play, clientbound, SET_BORDER_SIZE);

    /// `ClientboundSetBorderWarningDelayPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct SetBorderWarningDelay {
        #[var]
        pub warning_delay: i32,
    }
    packet!(
        SetBorderWarningDelay,
        play,
        clientbound,
        SET_BORDER_WARNING_DELAY
    );

    /// `ClientboundSetBorderWarningDistancePacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct SetBorderWarningDistance {
        #[var]
        pub warning_blocks: i32,
    }
    packet!(
        SetBorderWarningDistance,
        play,
        clientbound,
        SET_BORDER_WARNING_DISTANCE
    );

    /// `ClientboundSetHealthPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct SetHealth {
        pub health: f32,
        #[var]
        pub food: i32,
        pub saturation: f32,
    }
    packet!(SetHealth, play, clientbound, SET_HEALTH);

    /// `ClientboundCooldownPacket`: a cooldown group by name and how long it
    /// lasts in ticks. A duration of zero clears the group instead.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct Cooldown {
        pub cooldown_group: Identifier,
        #[var]
        pub duration: i32,
    }
    packet!(Cooldown, play, clientbound, COOLDOWN);

    /// `ClientboundUpdateTagsPacket`, kept raw for `rapidbot_world::tags`.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct UpdateTags {
        pub data: RemainingBytes,
    }
    packet!(UpdateTags, play, clientbound, UPDATE_TAGS);

    /// `ClientboundSetEntityMotionPacket`: velocity in `LpVec3` form.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct SetEntityMotion {
        #[var]
        pub entity_id: i32,
        pub movement: super::LpVec3,
    }
    packet!(SetEntityMotion, play, clientbound, SET_ENTITY_MOTION);

    /// `ClientboundSetPassengersPacket`: which entities ride a vehicle, in
    /// seat order.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct SetPassengers {
        #[var]
        pub vehicle: i32,
        pub passengers: Vec<rapidbot_buf::VarInt>,
    }
    packet!(SetPassengers, play, clientbound, SET_PASSENGERS);

    /// `ClientboundMoveVehiclePacket`: the authoritative position of the
    /// vehicle the client controls.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct MoveVehicle {
        pub moving_to: super::PositionAndRotation,
    }
    packet!(MoveVehicle, play, clientbound, MOVE_VEHICLE);

    /// `ClientboundPlayerLookAtPacket`: the server turns the player to face
    /// a point (or an entity, whose position the client looks up).
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct PlayerLookAt {
        /// `EntityAnchorArgument.Anchor`: 0 feet, 1 eyes.
        pub from_anchor: i32,
        pub x: f64,
        pub y: f64,
        pub z: f64,
        /// Entity ID and its anchor, when looking at an entity.
        pub entity: Option<(i32, i32)>,
    }
    packet!(PlayerLookAt, play, clientbound, PLAYER_LOOK_AT);

    impl Encode for PlayerLookAt {
        fn encode(&self, buf: &mut Vec<u8>) {
            use rapidbot_buf::VarInt;
            VarInt(self.from_anchor).encode(buf);
            self.x.encode(buf);
            self.y.encode(buf);
            self.z.encode(buf);
            self.entity.is_some().encode(buf);
            if let Some((id, anchor)) = self.entity {
                VarInt(id).encode(buf);
                VarInt(anchor).encode(buf);
            }
        }
    }

    impl Decode for PlayerLookAt {
        fn decode(buf: &mut &[u8]) -> Result<Self, rapidbot_buf::DecodeError> {
            use rapidbot_buf::VarInt;
            let from_anchor = VarInt::decode(buf)?.0;
            let (x, y, z) = (f64::decode(buf)?, f64::decode(buf)?, f64::decode(buf)?);
            let entity = if bool::decode(buf)? {
                Some((VarInt::decode(buf)?.0, VarInt::decode(buf)?.0))
            } else {
                None
            };
            Ok(Self {
                from_anchor,
                x,
                y,
                z,
                entity,
            })
        }
    }

    /// `ClientboundExplodePacket`, up to the knockback; particles and sound
    /// are left undecoded.
    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct Explode {
        pub center: super::Vec3,
        pub radius: f32,
        pub block_count: i32,
        pub player_knockback: Option<super::Vec3>,
        pub rest: RemainingBytes,
    }
    packet!(Explode, play, clientbound, EXPLODE);

    /// `ClientboundSetHeldSlotPacket`: the server changes the hotbar slot.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct SetHeldSlot {
        #[var]
        pub slot: i32,
    }
    packet!(SetHeldSlot, play, clientbound, SET_HELD_SLOT);

    /// `ClientboundContainerSetDataPacket`: one menu data slot (a furnace's
    /// progress, the crafter's slot states).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ContainerSetData {
        #[var]
        pub container_id: i32,
        pub id: i16,
        pub value: i16,
    }
    packet!(ContainerSetData, play, clientbound, CONTAINER_SET_DATA);

    /// `ClientboundTickingStatePacket`: the level's tick rate and whether it
    /// is frozen.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct TickingState {
        pub tick_rate: f32,
        pub frozen: bool,
    }
    packet!(TickingState, play, clientbound, TICKING_STATE);

    /// `ClientboundTickingStepPacket`: how many ticks to run while frozen.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct TickingStep {
        #[var]
        pub tick_steps: i32,
    }
    packet!(TickingStep, play, clientbound, TICKING_STEP);

    /// `ClientboundOpenScreenPacket`: only the container ID is decoded.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct OpenScreen {
        #[var]
        pub container_id: i32,
        pub rest: RemainingBytes,
    }
    packet!(OpenScreen, play, clientbound, OPEN_SCREEN);

    /// `ClientboundSystemChatPacket`.
    #[derive(Debug, Clone, PartialEq, Encode, Decode)]
    pub struct SystemChat {
        pub content: rapidbot_nbt::Tag,
        /// Shown above the hotbar instead of in chat.
        pub overlay: bool,
    }
    packet!(SystemChat, play, clientbound, SYSTEM_CHAT);

    /// `ClientboundHurtAnimationPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct HurtAnimation {
        #[var]
        pub entity_id: i32,
        pub yaw: f32,
    }
    packet!(HurtAnimation, play, clientbound, HURT_ANIMATION);

    /// `ClientboundDamageEventPacket`: only the damaged entity is decoded.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct DamageEvent {
        #[var]
        pub entity_id: i32,
        pub rest: RemainingBytes,
    }
    packet!(DamageEvent, play, clientbound, DAMAGE_EVENT);
}

pub mod serverbound {
    pub use super::common_serverbound::*;
    use rapidbot_buf::{Decode, DecodeError, Encode, VarInt};

    use super::{Input, LpVec3, PositionAndRotation, Vec3};
    use crate::packets::packet;

    /// `ServerboundAcceptTeleportationPacket`: the teleport ID plus where
    /// the client ended up.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct AcceptTeleportation {
        #[var]
        pub id: i32,
        pub x: f64,
        pub y: f64,
        pub z: f64,
        pub y_rot: f32,
        pub x_rot: f32,
    }
    packet!(AcceptTeleportation, play, serverbound, ACCEPT_TELEPORTATION);

    /// `ServerboundMovePlayerPacket.Pos`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct MovePlayerPos {
        pub pos: Vec3,
        /// [`super::move_flags`].
        pub flags: u8,
    }
    packet!(MovePlayerPos, play, serverbound, MOVE_PLAYER_POS);

    /// `ServerboundMovePlayerPacket.PosRot`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct MovePlayerPosRot {
        pub pos: Vec3,
        pub y_rot: f32,
        pub x_rot: f32,
        pub flags: u8,
    }
    packet!(MovePlayerPosRot, play, serverbound, MOVE_PLAYER_POS_ROT);

    /// `ServerboundMovePlayerPacket.Rot`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct MovePlayerRot {
        pub y_rot: f32,
        pub x_rot: f32,
        pub flags: u8,
    }
    packet!(MovePlayerRot, play, serverbound, MOVE_PLAYER_ROT);

    /// `ServerboundMoveVehiclePacket`: the position of a locally controlled
    /// vehicle.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct MoveVehicle {
        pub moving_to: PositionAndRotation,
    }
    packet!(MoveVehicle, play, serverbound, MOVE_VEHICLE);

    /// `ServerboundMovePlayerPacket.StatusOnly`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct MovePlayerStatusOnly {
        pub flags: u8,
    }
    packet!(
        MovePlayerStatusOnly,
        play,
        serverbound,
        MOVE_PLAYER_STATUS_ONLY
    );

    /// `ServerboundPlayerInputPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct PlayerInput {
        pub input: Input,
    }
    packet!(PlayerInput, play, serverbound, PLAYER_INPUT);

    /// `ServerboundPlayerLoadedPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct PlayerLoaded;
    packet!(PlayerLoaded, play, serverbound, PLAYER_LOADED);

    /// `ServerboundClientTickEndPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ClientTickEnd;
    packet!(ClientTickEnd, play, serverbound, CLIENT_TICK_END);

    /// `ServerboundChunkBatchReceivedPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct ChunkBatchReceived {
        pub desired_chunks_per_tick: f32,
    }
    packet!(ChunkBatchReceived, play, serverbound, CHUNK_BATCH_RECEIVED);

    /// `ServerboundPlayerAbilitiesPacket`: sent by `LocalPlayer.onUpdateAbilities`
    /// when creative flight is toggled.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct PlayerAbilities {
        /// 2 flying. (The other bits are server-owned.)
        pub flags: u8,
    }
    packet!(PlayerAbilities, play, serverbound, PLAYER_ABILITIES);

    /// `ServerboundPlayerCommandPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct PlayerCommand {
        #[var]
        pub entity_id: i32,
        pub action: PlayerCommandAction,
        #[var]
        pub data: i32,
    }
    packet!(PlayerCommand, play, serverbound, PLAYER_COMMAND);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub enum PlayerCommandAction {
        StopSleeping,
        StartSprinting,
        StopSprinting,
        StartRidingJump,
        StopRidingJump,
        OpenInventory,
        StartFallFlying,
    }

    /// A 256-byte `MessageSignature`.
    pub type MessageSignature = Box<[u8; 256]>;

    fn read_signature(buf: &mut &[u8]) -> Result<MessageSignature, DecodeError> {
        let mut signature = Box::new([0u8; 256]);
        signature.copy_from_slice(rapidbot_buf::take(buf, 256)?);
        Ok(signature)
    }

    /// `LastSeenMessages.Update`: what a chat packet says about the signed
    /// messages its sender has seen.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LastSeenUpdate {
        /// Messages received since the last update.
        pub offset: i32,
        /// Bit i set: slot i of the 20-message window (oldest first) holds
        /// a message.
        pub acknowledged: u32,
        pub checksum: u8,
    }

    impl Encode for LastSeenUpdate {
        fn encode(&self, out: &mut Vec<u8>) {
            VarInt(self.offset).encode(out);
            // ByteBufCodecs.fixedBitSet(20): three bytes, little-endian bits.
            out.extend_from_slice(&self.acknowledged.to_le_bytes()[..3]);
            out.push(self.checksum);
        }
    }

    impl Decode for LastSeenUpdate {
        fn decode(buf: &mut &[u8]) -> Result<Self, DecodeError> {
            let offset = VarInt::decode(buf)?.0;
            let bits = rapidbot_buf::take(buf, 3)?;
            let acknowledged = u32::from_le_bytes([bits[0], bits[1], bits[2], 0]);
            Ok(Self {
                offset,
                acknowledged,
                checksum: u8::decode(buf)?,
            })
        }
    }

    /// `ServerboundChatPacket`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Chat {
        /// At most 256 characters.
        pub message: String,
        /// `Instant` as Unix milliseconds.
        pub timestamp: i64,
        pub salt: i64,
        pub signature: Option<MessageSignature>,
        pub last_seen: LastSeenUpdate,
    }

    impl Encode for Chat {
        fn encode(&self, out: &mut Vec<u8>) {
            self.message.encode(out);
            self.timestamp.encode(out);
            self.salt.encode(out);
            self.signature.is_some().encode(out);
            if let Some(signature) = &self.signature {
                out.extend_from_slice(&signature[..]);
            }
            self.last_seen.encode(out);
        }
    }

    impl Decode for Chat {
        fn decode(buf: &mut &[u8]) -> Result<Self, DecodeError> {
            Ok(Self {
                message: String::decode(buf)?,
                timestamp: i64::decode(buf)?,
                salt: i64::decode(buf)?,
                signature: if bool::decode(buf)? {
                    Some(read_signature(buf)?)
                } else {
                    None
                },
                last_seen: LastSeenUpdate::decode(buf)?,
            })
        }
    }
    packet!(Chat, play, serverbound, CHAT);

    /// `ServerboundChatCommandPacket`: a command with nothing to sign,
    /// without its slash.
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct ChatCommand {
        pub command: String,
    }
    packet!(ChatCommand, play, serverbound, CHAT_COMMAND);

    /// `ServerboundChatCommandSignedPacket`: a command with `message`
    /// arguments, each signed if the client has a chat session.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ChatCommandSigned {
        pub command: String,
        pub timestamp: i64,
        pub salt: i64,
        /// `ArgumentSignatures`: argument name (at most 16 characters) and
        /// signature; at most 8.
        pub signatures: Vec<(String, MessageSignature)>,
        pub last_seen: LastSeenUpdate,
    }

    impl Encode for ChatCommandSigned {
        fn encode(&self, out: &mut Vec<u8>) {
            self.command.encode(out);
            self.timestamp.encode(out);
            self.salt.encode(out);
            VarInt(self.signatures.len() as i32).encode(out);
            for (name, signature) in &self.signatures {
                name.encode(out);
                out.extend_from_slice(&signature[..]);
            }
            self.last_seen.encode(out);
        }
    }

    impl Decode for ChatCommandSigned {
        fn decode(buf: &mut &[u8]) -> Result<Self, DecodeError> {
            let command = String::decode(buf)?;
            let timestamp = i64::decode(buf)?;
            let salt = i64::decode(buf)?;
            let count = VarInt::decode(buf)?.0;
            let mut signatures = Vec::new();
            for _ in 0..count {
                signatures.push((String::decode(buf)?, read_signature(buf)?));
            }
            Ok(Self {
                command,
                timestamp,
                salt,
                signatures,
                last_seen: LastSeenUpdate::decode(buf)?,
            })
        }
    }
    packet!(ChatCommandSigned, play, serverbound, CHAT_COMMAND_SIGNED);

    /// `ServerboundChatAckPacket`: sent when more than 64 signed messages
    /// arrived without the client saying anything.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ChatAck {
        #[var]
        pub offset: i32,
    }
    packet!(ChatAck, play, serverbound, CHAT_ACK);

    /// `ServerboundPlayerActionPacket`: digging and item actions. `pos` is
    /// a packed `BlockPos`, `direction` a `Direction` ordinal; `sequence`
    /// is zero unless the action predicts a block change.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct PlayerAction {
        pub action: PlayerActionKind,
        pub pos: i64,
        pub direction: u8,
        #[var]
        pub sequence: i32,
    }
    packet!(PlayerAction, play, serverbound, PLAYER_ACTION);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub enum PlayerActionKind {
        StartDestroyBlock,
        ChangeDestroyDirection,
        AbortDestroyBlock,
        StopDestroyBlock,
        DropAllItems,
        DropItem,
        ReleaseUseItem,
        SwapItemWithOffhand,
        Stab,
    }

    /// `ServerboundAttackPacket`: a left click on an entity.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct Attack {
        #[var]
        pub entity_id: i32,
    }
    packet!(Attack, play, serverbound, ATTACK);

    /// `ServerboundInteractPacket`: a right click on an entity.
    ///
    /// `entity_id` is the target entity, `hand` an `InteractionHand`
    /// (`0` main hand, `1` off hand), and `location` is the hit point
    /// relative to the entity's position, packed as an `LpVec3`.
    /// `using_secondary_action` is the sneak key.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct Interact {
        #[var]
        pub entity_id: i32,
        #[var]
        pub hand: i32,
        pub location: LpVec3,
        pub using_secondary_action: bool,
    }
    packet!(Interact, play, serverbound, INTERACT);

    /// `ServerboundPunchPacket`: the arm swung at something.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct Punch;
    packet!(Punch, play, serverbound, PUNCH);

    /// `ServerboundUseItemOnPacket`: a right click on a block.
    ///
    /// The fields are in the packet's order. `hand` is an
    /// `InteractionHand`: 0 main hand, 1 off hand. `direction` is a
    /// `Direction` ordinal, and the cursor is measured from the block's
    /// corner. `sequence` acknowledges predicted block changes; zero means
    /// no prediction.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct UseItemOn {
        #[var]
        pub hand: i32,
        pub pos: i64,
        #[var]
        pub direction: i32,
        pub cursor_x: f32,
        pub cursor_y: f32,
        pub cursor_z: f32,
        pub inside: bool,
        pub world_border: bool,
        #[var]
        pub sequence: i32,
    }
    packet!(UseItemOn, play, serverbound, USE_ITEM_ON);

    /// `ServerboundUseItemPacket`: a right click that is not on a block.
    ///
    /// `hand` is an `InteractionHand`: 0 main hand, 1 off hand. `sequence`
    /// acknowledges predicted block changes, and the rotation is the
    /// player's view when the button was clicked.
    #[derive(Debug, Clone, Copy, PartialEq, Encode, Decode)]
    pub struct UseItem {
        #[var]
        pub hand: i32,
        #[var]
        pub sequence: i32,
        pub y_rot: f32,
        pub x_rot: f32,
    }
    packet!(UseItem, play, serverbound, USE_ITEM);

    /// `ServerboundSetCarriedItemPacket`: the selected hotbar slot, 0 to 8.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct SetCarriedItem {
        pub slot: i16,
    }
    packet!(SetCarriedItem, play, serverbound, SET_CARRIED_ITEM);

    /// `ServerboundContainerClosePacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ContainerClose {
        #[var]
        pub container_id: i32,
    }
    packet!(ContainerClose, play, serverbound, CONTAINER_CLOSE);

    /// `ContainerInput`: the kind of click in `ServerboundContainerClickPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub enum ContainerInput {
        Pickup = 0,
        QuickMove = 1,
        Swap = 2,
        Clone = 3,
        Throw = 4,
        QuickCraft = 5,
        PickupAll = 6,
    }

    /// `HashedStack`: an item stack whose component values are represented by
    /// hashes. The client only needs the empty form and the no-components form
    /// for prediction; any stack carrying component changes is sent as empty,
    /// which makes the server send authoritative slot updates.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum HashedStack {
        Empty,
        Actual {
            item: u32,
            count: i32,
            added_components: Vec<(u32, i32)>,
            removed_components: Vec<u32>,
        },
    }

    impl Encode for HashedStack {
        fn encode(&self, buf: &mut Vec<u8>) {
            match self {
                Self::Empty => false.encode(buf),
                Self::Actual {
                    item,
                    count,
                    added_components,
                    removed_components,
                } => {
                    true.encode(buf);
                    VarInt(*item as i32).encode(buf);
                    VarInt(*count).encode(buf);
                    VarInt(added_components.len() as i32).encode(buf);
                    for (component, hash) in added_components {
                        VarInt(*component as i32).encode(buf);
                        hash.encode(buf);
                    }
                    VarInt(removed_components.len() as i32).encode(buf);
                    for component in removed_components {
                        VarInt(*component as i32).encode(buf);
                    }
                }
            }
        }
    }

    impl Decode for HashedStack {
        fn decode(buf: &mut &[u8]) -> Result<Self, DecodeError> {
            if !bool::decode(buf)? {
                return Ok(Self::Empty);
            }
            let item = VarInt::decode(buf)?.0 as u32;
            let count = VarInt::decode(buf)?.0;
            let added_count = VarInt::decode(buf)?.0;
            if !(0..=256).contains(&added_count) {
                return Err(DecodeError::Custom(
                    "hashed stack has too many added components".into(),
                ));
            }
            let mut added_components = Vec::with_capacity(added_count as usize);
            for _ in 0..added_count {
                let component = VarInt::decode(buf)?.0 as u32;
                let hash = i32::decode(buf)?;
                added_components.push((component, hash));
            }
            let removed_count = VarInt::decode(buf)?.0;
            if !(0..=256).contains(&removed_count) {
                return Err(DecodeError::Custom(
                    "hashed stack has too many removed components".into(),
                ));
            }
            let mut removed_components = Vec::with_capacity(removed_count as usize);
            for _ in 0..removed_count {
                removed_components.push(VarInt::decode(buf)?.0 as u32);
            }
            Ok(Self::Actual {
                item,
                count,
                added_components,
                removed_components,
            })
        }
    }

    /// `ServerboundContainerClickPacket`: a click in a container menu.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClickContainer {
        pub container_id: i32,
        pub state_id: i32,
        pub slot: i16,
        pub button: i8,
        pub input: ContainerInput,
        pub changed_slots: Vec<(i16, HashedStack)>,
        pub carried_item: HashedStack,
    }

    impl Encode for ClickContainer {
        fn encode(&self, buf: &mut Vec<u8>) {
            VarInt(self.container_id).encode(buf);
            VarInt(self.state_id).encode(buf);
            self.slot.encode(buf);
            self.button.encode(buf);
            self.input.encode(buf);
            VarInt(self.changed_slots.len() as i32).encode(buf);
            for (slot, stack) in &self.changed_slots {
                slot.encode(buf);
                stack.encode(buf);
            }
            self.carried_item.encode(buf);
        }
    }

    impl Decode for ClickContainer {
        fn decode(buf: &mut &[u8]) -> Result<Self, DecodeError> {
            let container_id = VarInt::decode(buf)?.0;
            let state_id = VarInt::decode(buf)?.0;
            let slot = i16::decode(buf)?;
            let button = i8::decode(buf)?;
            let input = ContainerInput::decode(buf)?;
            let changed_count = VarInt::decode(buf)?.0;
            if !(0..=128).contains(&changed_count) {
                return Err(DecodeError::Custom(
                    "container click has too many changed slots".into(),
                ));
            }
            let mut changed_slots = Vec::with_capacity(changed_count as usize);
            for _ in 0..changed_count {
                changed_slots.push((i16::decode(buf)?, HashedStack::decode(buf)?));
            }
            let carried_item = HashedStack::decode(buf)?;
            Ok(Self {
                container_id,
                state_id,
                slot,
                button,
                input,
                changed_slots,
                carried_item,
            })
        }
    }

    packet!(ClickContainer, play, serverbound, CONTAINER_CLICK);

    /// `ServerboundContainerButtonClickPacket`: an enchantment table or
    /// stonecutter button.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ClickContainerButton {
        #[var]
        pub container_id: i32,
        #[var]
        pub button_id: i32,
    }
    packet!(
        ClickContainerButton,
        play,
        serverbound,
        CONTAINER_BUTTON_CLICK
    );

    /// `ServerboundChatSessionUpdatePacket` (`RemoteChatSession.Data`).
    #[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
    pub struct ChatSessionUpdate {
        /// Random per session (`LocalChatSession.create`).
        pub session_id: uuid::Uuid,
        /// `ProfilePublicKey.Data`: expiry in Unix milliseconds,
        pub expires_at: i64,
        /// the X.509 public key (at most 512 bytes),
        pub public_key: rapidbot_buf::ByteArray,
        /// and Mojang's signature over it (at most 4096 bytes).
        pub key_signature: rapidbot_buf::ByteArray,
    }
    packet!(ChatSessionUpdate, play, serverbound, CHAT_SESSION_UPDATE);

    /// `ServerboundClientCommandPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ClientCommand {
        pub action: ClientCommandAction,
    }
    packet!(ClientCommand, play, serverbound, CLIENT_COMMAND);

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub enum ClientCommandAction {
        PerformRespawn,
        RequestStats,
        RequestGameruleValues,
    }

    /// `ServerboundConfigurationAcknowledgedPacket`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Encode, Decode)]
    pub struct ConfigurationAcknowledged;
    packet!(
        ConfigurationAcknowledged,
        play,
        serverbound,
        CONFIGURATION_ACKNOWLEDGED
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_entity_data_is_pos_type_then_compound() {
        let mut tag = rapidbot_nbt::Compound::default();
        tag.insert("id", rapidbot_nbt::Tag::String("minecraft:chest".into()));
        let packet = clientbound::BlockEntityData {
            pos: 0x0000_0040_0000_0002,
            type_id: 42,
            tag,
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        let mut body = bytes.as_slice();
        assert_eq!(i64::decode(&mut body).unwrap(), packet.pos);
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 42);
        assert_eq!(body.first(), Some(&rapidbot_nbt::id::COMPOUND));
        assert_eq!(
            clientbound::BlockEntityData::decode(&mut bytes.as_slice()),
            Ok(packet)
        );
    }

    #[test]
    fn optional_game_type_validates_full_varint() {
        for (wire, expected) in [
            (0, OptionalGameType(None)),
            (1, OptionalGameType(Some(GameType::Survival))),
            (4, OptionalGameType(Some(GameType::Spectator))),
        ] {
            let bytes = rapidbot_buf::to_bytes(&rapidbot_buf::VarInt(wire));
            assert_eq!(
                OptionalGameType::decode(&mut bytes.as_slice()),
                Ok(expected)
            );
        }

        for wire in [5, 257, i32::MAX, i32::MIN] {
            let bytes = rapidbot_buf::to_bytes(&rapidbot_buf::VarInt(wire));
            assert!(matches!(
                OptionalGameType::decode(&mut bytes.as_slice()),
                Err(rapidbot_buf::DecodeError::InvalidDiscriminant { ty: "optional game type", value }) if value == wire
            ));
        }
    }

    #[test]
    fn set_passengers_is_a_varint_list() {
        let packet = clientbound::SetPassengers {
            vehicle: 300,
            passengers: vec![rapidbot_buf::VarInt(7), rapidbot_buf::VarInt(9)],
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        let mut body = bytes.as_slice();
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 300);
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 2);
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 7);
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 9);
        assert!(body.is_empty());
        assert_eq!(
            clientbound::SetPassengers::decode(&mut bytes.as_slice()),
            Ok(packet)
        );
    }

    #[test]
    fn move_vehicle_is_position_then_rotation() {
        let packet = serverbound::MoveVehicle {
            moving_to: PositionAndRotation {
                position: Vec3 {
                    x: 1.5,
                    y: 64.0,
                    z: -2.5,
                },
                y_rot: 90.0,
                x_rot: -30.0,
            },
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        assert_eq!(bytes.len(), 32);
        assert_eq!(&bytes[..8], &1.5f64.to_be_bytes());
        assert_eq!(&bytes[8..16], &64.0f64.to_be_bytes());
        assert_eq!(&bytes[16..24], &(-2.5f64).to_be_bytes());
        assert_eq!(&bytes[24..28], &90.0f32.to_be_bytes());
        assert_eq!(&bytes[28..32], &(-30.0f32).to_be_bytes());
        assert_eq!(
            serverbound::MoveVehicle::decode(&mut bytes.as_slice()),
            Ok(packet)
        );
    }

    #[test]
    fn interact_uses_vanilla_field_order() {
        let packet = serverbound::Interact {
            entity_id: 300,
            hand: 1,
            location: LpVec3 {
                x: 0.5,
                y: 0.25,
                z: -0.5,
            },
            using_secondary_action: true,
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        // Entity ID and hand are VarInts.
        let mut body = bytes.as_slice();
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 300);
        assert_eq!(rapidbot_buf::VarInt::decode(&mut body).unwrap().0, 1);
        // The relative hit point follows as an LpVec3, then the sneak flag.
        let location = LpVec3::decode(&mut body).unwrap();
        assert!((location.x - 0.5).abs() < 0.001);
        assert!((location.y - 0.25).abs() < 0.001);
        assert!((location.z + 0.5).abs() < 0.001);
        assert_eq!(*body, [1]);
        let decoded = serverbound::Interact::decode(&mut bytes.as_slice()).unwrap();
        assert_eq!(
            (
                decoded.entity_id,
                decoded.hand,
                decoded.using_secondary_action
            ),
            (300, 1, true)
        );
        assert!((decoded.location.x - packet.location.x).abs() < 0.001);
        assert!((decoded.location.y - packet.location.y).abs() < 0.001);
        assert!((decoded.location.z - packet.location.z).abs() < 0.001);
    }

    #[test]
    fn use_item_on_uses_vanilla_field_order() {
        let packet = serverbound::UseItemOn {
            hand: 0,
            pos: 0x0000_0040_0000_0002,
            direction: 5,
            cursor_x: 0.25,
            cursor_y: 0.5,
            cursor_z: 0.75,
            inside: false,
            world_border: false,
            sequence: 7,
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        // Hand first (VarInt), then the packed BlockPos as a long.
        assert_eq!(bytes[0], 0);
        assert_eq!(&bytes[1..9], &packet.pos.to_be_bytes());
        // Direction is a VarInt too, then the three cursor floats.
        assert_eq!(bytes[9], 5);
        assert_eq!(&bytes[10..14], &packet.cursor_x.to_be_bytes());
        assert_eq!(&bytes[14..18], &packet.cursor_y.to_be_bytes());
        assert_eq!(&bytes[18..22], &packet.cursor_z.to_be_bytes());
        assert_eq!(&bytes[22..24], &[0, 0]);
        assert_eq!(bytes[24], 7);
        assert_eq!(bytes.len(), 25);
    }

    #[test]
    fn use_item_uses_vanilla_field_order() {
        let packet = serverbound::UseItem {
            hand: 1,
            sequence: 7,
            y_rot: 90.0,
            x_rot: -30.0,
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        // Hand, then sequence, then yaw and pitch.
        assert_eq!(&bytes[..2], &[1, 7]);
        assert_eq!(&bytes[2..6], &packet.y_rot.to_be_bytes());
        assert_eq!(&bytes[6..10], &packet.x_rot.to_be_bytes());
        assert_eq!(bytes.len(), 10);
    }

    #[test]
    fn container_click_uses_vanilla_field_order() {
        let packet = serverbound::ClickContainer {
            container_id: 3,
            state_id: 7,
            slot: 12,
            button: 0,
            input: serverbound::ContainerInput::Pickup,
            changed_slots: vec![(
                36,
                serverbound::HashedStack::Actual {
                    item: 5,
                    count: 2,
                    added_components: Vec::new(),
                    removed_components: Vec::new(),
                },
            )],
            carried_item: serverbound::HashedStack::Empty,
        };
        let bytes = rapidbot_buf::to_bytes(&packet);
        assert_eq!(
            bytes,
            [
                3, 7, // container, state
                0, 12, // short slot
                0, 0, // button, ContainerInput::Pickup
                1, 0, 36, // one changed slot, short key
                1, 5, 2, 0, 0, // ActualItem: item, count, no components
                0, // empty carried stack
            ]
        );
        assert_eq!(
            serverbound::ClickContainer::decode(&mut bytes.as_slice()),
            Ok(packet)
        );
    }

    #[test]
    fn hashed_stack_roundtrips_components() {
        let stack = serverbound::HashedStack::Actual {
            item: 17,
            count: 3,
            added_components: vec![(4, 0x0102_0304), (5, -7)],
            removed_components: vec![6, 7],
        };
        let bytes = rapidbot_buf::to_bytes(&stack);
        assert_eq!(
            serverbound::HashedStack::decode(&mut bytes.as_slice()),
            Ok(stack)
        );
        assert_eq!(
            rapidbot_buf::to_bytes(&serverbound::HashedStack::Empty),
            [0]
        );
    }

    #[test]
    fn container_click_rejects_oversized_slot_maps() {
        let mut bytes = vec![0, 0, 0, 0, 0, 0];
        rapidbot_buf::write_var_int(&mut bytes, 129);
        assert!(serverbound::ClickContainer::decode(&mut bytes.as_slice()).is_err());
    }

    #[test]
    fn lp_vec3_roundtrip() {
        for v in [
            (0.0, 0.0, 0.0),
            (0.1, -0.0784, 0.0),
            (0.0, 0.42, -0.9),
            (3.5, -12.0, 100.25),
        ] {
            let lp = LpVec3 {
                x: v.0,
                y: v.1,
                z: v.2,
            };
            let bytes = rapidbot_buf::to_bytes(&lp);
            let back = LpVec3::decode(&mut bytes.as_slice()).unwrap();
            let scale = v.0.abs().max(v.1.abs()).max(v.2.abs()).ceil().max(1.0);
            for (a, b) in [(back.x, v.0), (back.y, v.1), (back.z, v.2)] {
                assert!((a - b).abs() <= scale / 16000.0, "{a} vs {b}");
            }
        }
        assert_eq!(rapidbot_buf::to_bytes(&LpVec3::default()), [0]);
    }
}
