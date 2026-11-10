//! Network-only client: no world, physics, controller, frame loop or packet queue.
use rapidbot_auth::MinecraftAccount;
use rapidbot_buf::{ByteArray, Decode, Encode, Identifier};
use rapidbot_connect::{address, crypto};
use rapidbot_protocol::packets::{
    common::{ChatVisibility, ClientInformation, ParticleStatus, ResourcePackAction},
    configuration as config,
    handshake::{Intent, Intention},
    login, play,
};
use rapidbot_protocol::{Connection, Direction, PROTOCOL_VERSION, Packet, RawPacket, State};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct LoginRejected(String);
impl std::fmt::Display for LoginRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "login rejected: {}", self.0)
    }
}
impl std::error::Error for LoginRejected {}
fn throttled(error: &Error) -> bool {
    error
        .downcast_ref::<LoginRejected>()
        .is_some_and(|e| e.0.to_ascii_lowercase().contains("connection throttled"))
}

type ConnectGate = Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>;
fn connect_gate(socket: SocketAddr) -> ConnectGate {
    static GATES: OnceLock<Mutex<HashMap<SocketAddr, ConnectGate>>> = OnceLock::new();
    GATES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap()
        .entry(socket)
        .or_default()
        .clone()
}

async fn connect_login(
    target: &str,
    account: &Account,
    cookies: &Cookies,
    transfer: bool,
    status: &impl Fn(&str),
    spacing: Duration,
    backoff: Duration,
) -> Result<Connection> {
    let addr = tokio::time::timeout(TIMEOUT, address::resolve(target)).await??;
    let gate = connect_gate(addr.socket);
    for attempt in 0..3 {
        // Shared across account worker runtimes; the timestamp is the actual
        // attempt time, not a reservation which could expire before scheduling.
        status("같은 서버의 접속 간격을 기다리는 중...");
        let mut last = gate.lock().await;
        if let Some(previous) = *last {
            tokio::time::sleep_until(previous + spacing).await;
        }
        *last = Some(tokio::time::Instant::now());
        status("서버에 연결 중...");
        let connection = tokio::time::timeout(TIMEOUT, Connection::connect(addr.socket)).await;
        drop(last);
        let mut conn = connection??;
        send(
            &mut conn,
            &Intention {
                protocol_version: PROTOCOL_VERSION,
                host: addr.handshake_host.as_str().into(),
                port: addr.handshake_port,
                intent: if transfer {
                    Intent::Transfer
                } else {
                    Intent::Login
                },
            },
        )
        .await?;
        let result =
            tokio::time::timeout(Duration::from_secs(90), login(&mut conn, account, cookies))
                .await?;
        match result {
            Ok(()) => return Ok(conn),
            Err(error) if throttled(&error) && attempt < 2 => {
                drop(conn);
                let delay = backoff * (attempt + 1);
                status(&format!(
                    "서버 접속 간격 제한 · {}초 후 재시도 ({}/2)",
                    delay.as_secs(),
                    attempt + 1
                ));
                tokio::time::sleep(delay).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("each final login attempt returns")
}

/// An online token is required by the production CLI. Offline is for local tests.
pub enum Account {
    Online(MinecraftAccount),
    Offline(String),
}
impl Account {
    fn identity(&self) -> (&str, uuid::Uuid) {
        match self {
            Self::Online(a) => (&a.name, a.id),
            Self::Offline(n) => (n, crypto::offline_uuid(n)),
        }
    }
}

#[derive(Default)]
struct Player {
    position: play::Vec3,
    yaw: f32,
    pitch: f32,
    loaded: bool,
    positioned: bool,
    chunks_started: bool,
}
impl Player {
    fn teleport(
        &mut self,
        packet: &play::clientbound::PlayerPosition,
    ) -> play::serverbound::AcceptTeleportation {
        use play::relative as r;
        let change = packet.change;
        let relative = |flag| packet.relatives & flag != 0;
        self.position.x = change.position.x + if relative(r::X) { self.position.x } else { 0.0 };
        self.position.y = change.position.y + if relative(r::Y) { self.position.y } else { 0.0 };
        self.position.z = change.position.z + if relative(r::Z) { self.position.z } else { 0.0 };
        self.yaw = change.y_rot + if relative(r::Y_ROT) { self.yaw } else { 0.0 };
        self.pitch =
            (change.x_rot + if relative(r::X_ROT) { self.pitch } else { 0.0 }).clamp(-90.0, 90.0);
        self.positioned = true;
        // Velocity is never integrated in this client and is not part of the 777 teleport reply.
        play::serverbound::AcceptTeleportation {
            id: packet.id,
            x: self.position.x,
            y: self.position.y,
            z: self.position.z,
            y_rot: self.yaw,
            x_rot: self.pitch,
        }
    }
}

#[derive(Default)]
struct Cookies(HashMap<Identifier, Vec<u8>>);
impl Cookies {
    fn store(&mut self, key: Identifier, value: Vec<u8>) -> Result<()> {
        if value.len() > 5120 || (!self.0.contains_key(&key) && self.0.len() >= 32) {
            return Err("server cookie limit exceeded".into());
        }
        self.0.insert(key, value);
        Ok(())
    }
    fn get(&self, key: &Identifier) -> Option<ByteArray> {
        self.0.get(key).cloned().map(ByteArray)
    }
}

async fn send<P: Packet>(conn: &mut Connection, packet: &P) -> Result<()> {
    tokio::time::timeout(TIMEOUT, conn.send(packet)).await??;
    Ok(())
}
fn validate(state: State, packet: &RawPacket) -> Result<()> {
    if state
        .packet_name(Direction::Clientbound, packet.id)
        .is_none()
    {
        return Err(format!("unknown {state:?} packet ID {}", packet.id).into());
    }
    Ok(())
}
async fn settings(conn: &mut Connection) -> Result<()> {
    let mut brand = Vec::new();
    "rapidbot-afk".encode(&mut brand);
    send(
        conn,
        &config::serverbound::CustomPayload {
            channel: "minecraft:brand".into(),
            data: rapidbot_buf::RemainingBytes(brand),
        },
    )
    .await?;
    send(
        conn,
        &config::serverbound::ClientInformation(ClientInformation {
            view_distance: 2,
            chat_visibility: ChatVisibility::Hidden,
            particle_status: ParticleStatus::Minimal,
            ..Default::default()
        }),
    )
    .await
}
async fn login(conn: &mut Connection, account: &Account, cookies: &Cookies) -> Result<()> {
    use login::{clientbound as cb, serverbound as sb};
    let (name, id) = account.identity();
    send(
        conn,
        &sb::Hello {
            name: name.into(),
            profile_id: id,
        },
    )
    .await?;
    let mut encrypted = false;
    loop {
        let packet = conn.recv().await?;
        validate(State::Login, &packet)?;
        match packet.id {
            cb::Hello::ID => {
                if encrypted {
                    return Err("duplicate encryption request".into());
                }
                let hello = packet.decode::<cb::Hello>()?;
                let secret = crypto::generate_secret();
                if hello.should_authenticate {
                    let Account::Online(account) = account else {
                        return Err("online account required".into());
                    };
                    let hash =
                        crypto::server_hash(&hello.server_id.0, &secret, &hello.public_key.0);
                    tokio::time::timeout(
                        TIMEOUT,
                        rapidbot_auth::join_server(&account.access_token, account.id, &hash),
                    )
                    .await??;
                }
                send(
                    conn,
                    &sb::Key {
                        key: ByteArray(crypto::rsa_encrypt(&hello.public_key.0, &secret)?),
                        encrypted_challenge: ByteArray(crypto::rsa_encrypt(
                            &hello.public_key.0,
                            &hello.challenge.0,
                        )?),
                    },
                )
                .await?;
                conn.enable_encryption(&secret);
                encrypted = true;
            }
            cb::LoginCompression::ID => {
                conn.set_compression(packet.decode::<cb::LoginCompression>()?.threshold)
            }
            cb::CustomQuery::ID => {
                let q = packet.decode::<cb::CustomQuery>()?;
                send(
                    conn,
                    &sb::CustomQueryAnswer {
                        transaction_id: q.transaction_id,
                        payload: None,
                    },
                )
                .await?;
            }
            cb::CookieRequest::ID => {
                let key = packet.decode::<cb::CookieRequest>()?.key;
                let payload = cookies.get(&key);
                send(conn, &sb::CookieResponse { key, payload }).await?;
            }
            cb::LoginDisconnect::ID => {
                return Err(LoginRejected(packet.decode::<cb::LoginDisconnect>()?.reason.0).into());
            }
            cb::LoginFinished::ID => {
                packet.decode::<cb::LoginFinished>()?;
                send(conn, &sb::LoginAcknowledged).await?;
                settings(conn).await?;
                return Ok(());
            }
            _ => return Err("unexpected login packet".into()),
        }
    }
}

/// Runs until disconnect/error or until the caller drops this future (e.g. Ctrl+C).
/// Transfers are supported with bounded cookies and at most eight consecutive redirects.
/// There is deliberately no automatic reconnect or periodic gameplay traffic.
pub async fn run(server: &str, account: &Account, accept_code_of_conduct: bool) -> Result<()> {
    run_with_status(server, account, accept_code_of_conduct, |_| {}).await
}

/// Same network-only session, with status notifications for a launcher.
pub async fn run_with_status(
    server: &str,
    account: &Account,
    accept_code_of_conduct: bool,
    status: impl Fn(&str),
) -> Result<()> {
    let mut target = server.to_owned();
    let mut cookies = Cookies::default();
    for transfer in 0..=8 {
        let mut conn = connect_login(
            &target,
            account,
            &cookies,
            transfer != 0,
            &status,
            Duration::from_secs(5),
            Duration::from_secs(10),
        )
        .await?;
        status("로그인 성공 · 서버 설정 수신 중...");
        let mut session = Session::default();
        loop {
            let packet = conn.recv().await?;
            let was_loaded = session.player.loaded;
            if let Some(next) = session
                .handle(
                    &mut conn,
                    packet,
                    account,
                    &mut cookies,
                    accept_code_of_conduct,
                )
                .await?
            {
                target = next;
                break;
            }
            if session.player.loaded && !was_loaded {
                status("접속 완료 · AFK 실행 중");
            }
        }
    }
    Err("server transfer limit exceeded".into())
}

#[derive(Default)]
struct ChatReceipts {
    next_index: i32,
    pending: i32,
    last_signature: Option<[u8; 256]>,
}
impl ChatReceipts {
    // Messages are never displayed or signed by AFK. Track receipt only, not trust.
    fn receive(&mut self, mut body: &[u8]) -> Result<Option<i32>> {
        let index = rapidbot_buf::VarInt::decode(&mut body)?.0;
        if index != self.next_index {
            return Err("invalid chat sequence".into());
        }
        self.next_index = self
            .next_index
            .checked_add(1)
            .ok_or("chat sequence overflow")?;
        uuid::Uuid::decode(&mut body)?;
        rapidbot_buf::VarInt::decode(&mut body)?;
        if bool::decode(&mut body)? {
            let mut signature = [0; 256];
            signature.copy_from_slice(rapidbot_buf::take(&mut body, 256)?);
            if self.last_signature.as_ref() != Some(&signature) {
                self.last_signature = Some(signature);
                self.pending += 1;
                if self.pending > 64 {
                    return Ok(Some(std::mem::take(&mut self.pending)));
                }
            }
        }
        Ok(None)
    }
}

struct Session {
    state: State,
    player: Player,
    bundle: bool,
    bundle_count: usize,
    chat: ChatReceipts,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            state: State::Configuration,
            player: Player::default(),
            bundle: false,
            bundle_count: 0,
            chat: ChatReceipts::default(),
        }
    }
}
impl Session {
    async fn handle(
        &mut self,
        conn: &mut Connection,
        packet: RawPacket,
        account: &Account,
        cookies: &mut Cookies,
        accept_conduct: bool,
    ) -> Result<Option<String>> {
        validate(self.state, &packet)?;
        // Common packets have identical payloads but different state-specific IDs.
        macro_rules! common {
            ($cb:ident,$sb:ident) => {
                match packet.id {
                    $cb::KeepAlive::ID => {
                        send(
                            conn,
                            &$sb::KeepAlive {
                                id: packet.decode::<$cb::KeepAlive>()?.id,
                            },
                        )
                        .await?;
                        return Ok(None);
                    }
                    $cb::Ping::ID => {
                        send(
                            conn,
                            &$sb::Pong {
                                id: packet.decode::<$cb::Ping>()?.id,
                            },
                        )
                        .await?;
                        return Ok(None);
                    }
                    $cb::Disconnect::ID => {
                        return Err(format!(
                            "server disconnected: {:?}",
                            packet.decode::<$cb::Disconnect>()?.reason
                        )
                        .into());
                    }
                    $cb::CookieRequest::ID => {
                        let key = packet.decode::<$cb::CookieRequest>()?.key;
                        let payload = cookies.get(&key);
                        send(conn, &$sb::CookieResponse { key, payload }).await?;
                        return Ok(None);
                    }
                    $cb::StoreCookie::ID => {
                        let p = packet.decode::<$cb::StoreCookie>()?;
                        cookies.store(p.key, p.payload.0)?;
                        return Ok(None);
                    }
                    $cb::ResourcePackPush::ID => {
                        let p = packet.decode::<$cb::ResourcePackPush>()?;
                        send(
                            conn,
                            &$sb::ResourcePack {
                                id: p.id,
                                action: ResourcePackAction::Declined,
                            },
                        )
                        .await?;
                        if p.required {
                            return Err(
                                "server requires a resource pack; AFK client declines downloads"
                                    .into(),
                            );
                        }
                        return Ok(None);
                    }
                    $cb::Transfer::ID => {
                        let p = packet.decode::<$cb::Transfer>()?;
                        let port = u16::try_from(p.port)?;
                        if port == 0 || p.host.is_empty() {
                            return Err("invalid transfer target".into());
                        }
                        return Ok(Some(if p.host.contains(':') {
                            format!("[{}]:{port}", p.host)
                        } else {
                            format!("{}:{port}", p.host)
                        }));
                    }
                    _ => {}
                }
            };
        }
        match self.state {
            State::Configuration => {
                use config::{clientbound as cb, serverbound as sb};
                common!(cb, sb);
                match packet.id {
                    cb::ResetChat::ID => {
                        packet.decode::<cb::ResetChat>()?;
                        self.chat = ChatReceipts::default();
                    }
                    cb::SelectKnownPacks::ID => {
                        packet.decode::<cb::SelectKnownPacks>()?;
                        send(conn, &sb::SelectKnownPacks { packs: vec![] }).await?;
                    }
                    cb::CodeOfConduct::ID => {
                        let conduct = packet.decode::<cb::CodeOfConduct>()?;
                        if !accept_conduct {
                            return Err(format!("Server code of conduct (rerun with --accept-code-of-conduct after reviewing):\n{}",conduct.text).into());
                        }
                        send(conn, &sb::AcceptCodeOfConduct).await?;
                    }
                    cb::FinishConfiguration::ID => {
                        packet.decode::<cb::FinishConfiguration>()?;
                        send(conn, &sb::FinishConfiguration).await?;
                        self.state = State::Play;
                        self.player = Player::default();
                    }
                    _ => {} // Consume registries/tags without materializing a world.
                }
            }
            State::Play => {
                use play::{clientbound as cb, serverbound as sb};
                if packet.id == cb::BundleDelimiter::ID {
                    packet.decode::<cb::BundleDelimiter>()?;
                    self.bundle = !self.bundle;
                    self.bundle_count = 0;
                    return Ok(None);
                }
                if self.bundle {
                    self.bundle_count += 1;
                    if self.bundle_count > 4096 {
                        return Err("bundle packet limit exceeded".into());
                    }
                }
                common!(cb, sb);
                match packet.id {
                    cb::Login::ID => {
                        packet.decode::<cb::Login>()?;
                        self.player = Player::default();
                        if let Account::Online(a) = account {
                            if let Some(k) = &a.chat_keys {
                                send(
                                    conn,
                                    &sb::ChatSessionUpdate {
                                        session_id: uuid::Uuid::new_v4(),
                                        expires_at: k.expires_at,
                                        public_key: ByteArray(k.public_key_der.clone()),
                                        key_signature: ByteArray(k.signature_v2.clone()),
                                    },
                                )
                                .await?;
                            }
                        }
                        eprintln!("AFK play session active (no game ticks).");
                    }
                    rapidbot_protocol::ids::play::clientbound::PLAYER_CHAT => {
                        if let Some(offset) = self.chat.receive(&packet.body)? {
                            send(conn, &sb::ChatAck { offset }).await?;
                        }
                    }
                    cb::Respawn::ID => {
                        packet.decode::<cb::Respawn>()?;
                        self.player.loaded = false;
                        self.player.positioned = false;
                        self.player.chunks_started = false;
                    }
                    cb::PlayerPosition::ID => {
                        let p = packet.decode::<cb::PlayerPosition>()?;
                        let reply = self.player.teleport(&p);
                        send(conn, &reply).await?;
                    }
                    cb::PlayerRotation::ID => {
                        let p = packet.decode::<cb::PlayerRotation>()?;
                        self.player.yaw =
                            p.y_rot + if p.relative_y { self.player.yaw } else { 0.0 };
                        self.player.pitch = (p.x_rot
                            + if p.relative_x { self.player.pitch } else { 0.0 })
                        .clamp(-90.0, 90.0);
                        send(
                            conn,
                            &sb::MovePlayerRot {
                                y_rot: self.player.yaw,
                                x_rot: self.player.pitch,
                                flags: 0,
                            },
                        )
                        .await?;
                    }
                    cb::GameEvent::ID => {
                        let p = packet.decode::<cb::GameEvent>()?;
                        if p.event == cb::GameEvent::LEVEL_CHUNKS_LOAD_START {
                            self.player.chunks_started = true;
                        }
                    }
                    cb::ChunkBatchStart::ID => {
                        packet.decode::<cb::ChunkBatchStart>()?;
                    }
                    cb::ChunkBatchFinished::ID => {
                        packet.decode::<cb::ChunkBatchFinished>()?;
                        send(
                            conn,
                            &sb::ChunkBatchReceived {
                                desired_chunks_per_tick: 1.0,
                            },
                        )
                        .await?;
                    }
                    cb::StartConfiguration::ID => {
                        packet.decode::<cb::StartConfiguration>()?;
                        if self.bundle {
                            return Err("state change within bundle".into());
                        }
                        send(conn, &sb::ConfigurationAcknowledged).await?;
                        self.state = State::Configuration;
                        self.player = Player::default();
                        settings(conn).await?;
                    }
                    _ => {} // Known gameplay payloads are discarded before NBT/entity/chunk decoding.
                }
                if !self.player.loaded && self.player.positioned && self.player.chunks_started {
                    send(conn, &sb::PlayerLoaded).await?;
                    self.player.loaded = true;
                }
            }
            _ => return Err("invalid AFK protocol state".into()),
        }
        Ok(None)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};
    async fn pair() -> (Connection, Connection) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        (
            Connection::from_stream(client.unwrap()).unwrap(),
            Connection::from_stream(server.unwrap().0).unwrap(),
        )
    }
    fn raw<P: Packet>(p: &P) -> RawPacket {
        let mut body = vec![];
        p.encode(&mut body);
        RawPacket { id: P::ID, body }
    }
    async fn server_send<P: Packet>(c: &mut Connection, p: &P) {
        c.writer.queue_raw(&p.to_frame_bytes()).unwrap();
        c.writer.flush().await.unwrap();
    }
    async fn expect<P: Packet>(c: &mut Connection) -> P {
        let raw = tokio::time::timeout(Duration::from_secs(2), c.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(raw.id, P::ID);
        P::from_body(&raw.body).unwrap()
    }
    #[test]
    fn relative_teleport_and_pitch_clamp() {
        let mut player = Player::default();
        let mut p = play::clientbound::PlayerPosition {
            id: 41,
            change: play::PositionMoveRotation {
                position: play::Vec3 {
                    x: 10.0,
                    y: 64.0,
                    z: 20.0,
                },
                delta_movement: Default::default(),
                y_rot: 80.0,
                x_rot: 120.0,
            },
            relatives: 0,
        };
        assert_eq!(player.teleport(&p).x_rot, 90.0);
        p.change.position.x = 2.0;
        p.change.y_rot = 10.0;
        p.relatives = play::relative::X | play::relative::Y_ROT;
        let reply = player.teleport(&p);
        assert_eq!(reply.x, 12.0);
        assert_eq!(reply.y_rot, 90.0);
        assert_eq!(reply.id, 41);
    }
    #[test]
    fn cookies_and_unknown_ids_are_bounded() {
        let mut c = Cookies::default();
        assert!(c.store("test:a".into(), vec![0; 5121]).is_err());
        for i in 0..32 {
            c.store(format!("test:{i}").as_str().into(), vec![])
                .unwrap();
        }
        assert!(c.store("test:overflow".into(), vec![]).is_err());
        assert!(
            validate(
                State::Play,
                &RawPacket {
                    id: i32::MAX,
                    body: vec![]
                }
            )
            .is_err()
        );
    }
    #[tokio::test]
    async fn login_throttle_retries_are_delayed_bounded_and_specific() {
        for (reason, rejections, succeed) in [
            (
                "Connection throttled! Please wait before reconnecting.",
                1,
                true,
            ),
            (
                "Connection throttled! Please wait before reconnecting.",
                3,
                false,
            ),
            ("You are not whitelisted", 1, false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let server = tokio::spawn(async move {
                let mut previous = None;
                for attempt in 0..rejections + usize::from(succeed) {
                    let (stream, _) = listener.accept().await.unwrap();
                    let now = tokio::time::Instant::now();
                    if let Some(previous) = previous {
                        assert!(now.duration_since(previous) >= Duration::from_millis(20));
                    }
                    previous = Some(now);
                    let mut connection = Connection::from_stream(stream).unwrap();
                    expect::<Intention>(&mut connection).await;
                    let hello = expect::<login::serverbound::Hello>(&mut connection).await;
                    if attempt < rejections {
                        server_send(
                            &mut connection,
                            &login::clientbound::LoginDisconnect {
                                reason: reason.into(),
                            },
                        )
                        .await;
                    } else {
                        server_send(
                            &mut connection,
                            &login::clientbound::LoginFinished {
                                profile: login::GameProfile {
                                    id: hello.profile_id,
                                    name: hello.name,
                                    properties: vec![],
                                },
                                session_id: uuid::Uuid::new_v4(),
                            },
                        )
                        .await;
                        expect::<login::serverbound::LoginAcknowledged>(&mut connection).await;
                        expect::<config::serverbound::CustomPayload>(&mut connection).await;
                        expect::<config::serverbound::ClientInformation>(&mut connection).await;
                    }
                }
            });
            let messages = Mutex::new(Vec::new());
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                connect_login(
                    &address,
                    &Account::Offline("RetryTest".into()),
                    &Cookies::default(),
                    false,
                    &|s| messages.lock().unwrap().push(s.to_owned()),
                    Duration::from_millis(20),
                    Duration::from_millis(20),
                ),
            )
            .await
            .unwrap();
            assert_eq!(result.is_ok(), succeed);
            let retries = messages
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.contains("재시도"))
                .count();
            assert_eq!(retries, if succeed { 1 } else { rejections - 1 });
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn two_accounts_share_one_server_without_sharing_connections() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let first_address = address.clone();
            let first = tokio::spawn(async move {
                run(&first_address, &Account::Offline("First".into()), false).await
            });
            let second = tokio::spawn(async move {
                run(&address, &Account::Offline("Second".into()), false).await
            });
            let mut connections = HashMap::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut connection = Connection::from_stream(stream).unwrap();
                expect::<Intention>(&mut connection).await;
                let hello = expect::<login::serverbound::Hello>(&mut connection).await;
                assert_eq!(hello.profile_id, crypto::offline_uuid(&hello.name.0));
                let threshold = if hello.name.0 == "First" { 32 } else { 64 };
                server_send(
                    &mut connection,
                    &login::clientbound::LoginCompression { threshold },
                )
                .await;
                connection.set_compression(threshold);
                server_send(
                    &mut connection,
                    &login::clientbound::LoginFinished {
                        profile: login::GameProfile {
                            id: hello.profile_id,
                            name: hello.name.clone(),
                            properties: vec![],
                        },
                        session_id: uuid::Uuid::new_v4(),
                    },
                )
                .await;
                expect::<login::serverbound::LoginAcknowledged>(&mut connection).await;
                expect::<config::serverbound::CustomPayload>(&mut connection).await;
                expect::<config::serverbound::ClientInformation>(&mut connection).await;
                connections.insert(hello.name.0, connection);
            }
            assert_eq!(connections.len(), 2);
            for (name, connection) in &mut connections {
                let id = if name == "First" { 101 } else { 202 };
                server_send(connection, &config::clientbound::KeepAlive { id }).await;
                assert_eq!(
                    expect::<config::serverbound::KeepAlive>(connection)
                        .await
                        .id,
                    id
                );
                server_send(
                    connection,
                    &config::clientbound::StoreCookie {
                        key: "test:account".into(),
                        payload: ByteArray(name.as_bytes().to_vec()),
                    },
                )
                .await;
                server_send(
                    connection,
                    &config::clientbound::CookieRequest {
                        key: "test:account".into(),
                    },
                )
                .await;
                assert_eq!(
                    expect::<config::serverbound::CookieResponse>(connection)
                        .await
                        .payload
                        .unwrap()
                        .0,
                    name.as_bytes()
                );
            }
            first.abort();
            assert!(first.await.unwrap_err().is_cancelled());
            assert!(connections.get_mut("First").unwrap().recv().await.is_err());
            let remaining = connections.get_mut("Second").unwrap();
            server_send(remaining, &config::clientbound::KeepAlive { id: 303 }).await;
            assert_eq!(
                expect::<config::serverbound::KeepAlive>(remaining).await.id,
                303
            );
            assert!(!second.is_finished());
            second.abort();
            assert!(second.await.unwrap_err().is_cancelled());
        })
        .await
        .expect("concurrent connections timed out");
    }
    #[tokio::test]
    async fn login_compression_and_configuration_over_tcp() {
        let (mut client, mut server) = pair().await;
        let server_task = tokio::spawn(async move {
            let hello = expect::<login::serverbound::Hello>(&mut server).await;
            assert_eq!(hello.name.0, "AfkTest");
            server_send(
                &mut server,
                &login::clientbound::LoginCompression { threshold: 32 },
            )
            .await;
            server.set_compression(32);
            server_send(
                &mut server,
                &login::clientbound::CustomQuery {
                    transaction_id: 7,
                    channel: "test:query".into(),
                    payload: rapidbot_buf::RemainingBytes(vec![]),
                },
            )
            .await;
            assert!(
                expect::<login::serverbound::CustomQueryAnswer>(&mut server)
                    .await
                    .payload
                    .is_none()
            );
            server_send(
                &mut server,
                &login::clientbound::LoginFinished {
                    profile: login::GameProfile {
                        id: crypto::offline_uuid("AfkTest"),
                        name: "AfkTest".into(),
                        properties: vec![],
                    },
                    session_id: uuid::Uuid::nil(),
                },
            )
            .await;
            expect::<login::serverbound::LoginAcknowledged>(&mut server).await;
            expect::<config::serverbound::CustomPayload>(&mut server).await;
            assert_eq!(
                expect::<config::serverbound::ClientInformation>(&mut server)
                    .await
                    .0
                    .view_distance,
                2
            );
        });
        login(
            &mut client,
            &Account::Offline("AfkTest".into()),
            &Cookies::default(),
        )
        .await
        .unwrap();
        server_task.await.unwrap();
    }
    #[tokio::test]
    async fn responses_reconfiguration_and_discard_over_tcp() {
        let (mut client, mut server) = pair().await;
        let mut session = Session::default();
        let mut cookies = Cookies::default();
        let account = Account::Offline("Test".into());
        session
            .handle(
                &mut client,
                raw(&config::clientbound::KeepAlive { id: 17 }),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            expect::<config::serverbound::KeepAlive>(&mut server)
                .await
                .id,
            17
        );
        session
            .handle(
                &mut client,
                raw(&config::clientbound::Ping { id: 19 }),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            expect::<config::serverbound::Pong>(&mut server).await.id,
            19
        );
        session
            .handle(
                &mut client,
                raw(&config::clientbound::FinishConfiguration),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        expect::<config::serverbound::FinishConfiguration>(&mut server).await;
        assert_eq!(session.state, State::Play);
        // A large, uninterpreted chunk payload never becomes a chunk/NBT object.
        session
            .handle(
                &mut client,
                RawPacket {
                    id: play::clientbound::LevelChunkWithLight::ID,
                    body: vec![0; 1_000_000],
                },
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        session
            .handle(
                &mut client,
                raw(&play::clientbound::KeepAlive { id: 23 }),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            expect::<play::serverbound::KeepAlive>(&mut server).await.id,
            23
        );
        session
            .handle(
                &mut client,
                raw(&play::clientbound::GameEvent {
                    event: 13,
                    param: 0.0,
                }),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        let position = play::clientbound::PlayerPosition {
            id: 1,
            change: play::PositionMoveRotation {
                position: play::Vec3 {
                    x: 1.0,
                    y: 64.0,
                    z: 2.0,
                },
                delta_movement: Default::default(),
                y_rot: 0.0,
                x_rot: 0.0,
            },
            relatives: 0,
        };
        session
            .handle(&mut client, raw(&position), &account, &mut cookies, false)
            .await
            .unwrap();
        assert_eq!(
            expect::<play::serverbound::AcceptTeleportation>(&mut server)
                .await
                .y,
            64.0
        );
        expect::<play::serverbound::PlayerLoaded>(&mut server).await;
        session
            .handle(&mut client, raw(&position), &account, &mut cookies, false)
            .await
            .unwrap();
        expect::<play::serverbound::AcceptTeleportation>(&mut server).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(30), server.recv())
                .await
                .is_err(),
            "no duplicate loaded packet or periodic ticks"
        );
        session
            .handle(
                &mut client,
                raw(&play::clientbound::ChunkBatchFinished { batch_size: 1 }),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            expect::<play::serverbound::ChunkBatchReceived>(&mut server)
                .await
                .desired_chunks_per_tick,
            1.0
        );
        session
            .handle(
                &mut client,
                raw(&play::clientbound::StartConfiguration),
                &account,
                &mut cookies,
                false,
            )
            .await
            .unwrap();
        expect::<play::serverbound::ConfigurationAcknowledged>(&mut server).await;
        expect::<config::serverbound::CustomPayload>(&mut server).await;
        expect::<config::serverbound::ClientInformation>(&mut server).await;
        assert_eq!(session.state, State::Configuration);
        assert!(!session.player.loaded);
    }
    #[tokio::test]
    async fn transfer_cookies_and_malformed_required_packet() {
        let (mut client, mut server) = pair().await;
        let mut s = Session::default();
        let mut cookies = Cookies::default();
        let a = Account::Offline("Test".into());
        s.handle(
            &mut client,
            raw(&config::clientbound::StoreCookie {
                key: "test:cookie".into(),
                payload: ByteArray(vec![1, 2, 3]),
            }),
            &a,
            &mut cookies,
            false,
        )
        .await
        .unwrap();
        s.handle(
            &mut client,
            raw(&config::clientbound::CookieRequest {
                key: "test:cookie".into(),
            }),
            &a,
            &mut cookies,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            expect::<config::serverbound::CookieResponse>(&mut server)
                .await
                .payload
                .unwrap()
                .0,
            vec![1, 2, 3]
        );
        assert_eq!(
            s.handle(
                &mut client,
                raw(&config::clientbound::Transfer {
                    host: "::1".into(),
                    port: 25565
                }),
                &a,
                &mut cookies,
                false
            )
            .await
            .unwrap(),
            Some("[::1]:25565".into())
        );
        assert!(
            s.handle(
                &mut client,
                RawPacket {
                    id: config::clientbound::KeepAlive::ID,
                    body: vec![0]
                },
                &a,
                &mut cookies,
                false
            )
            .await
            .is_err()
        );
    }
    #[tokio::test]
    async fn encryption_handshake_over_tcp() {
        use rsa::{Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey, pkcs8::EncodePublicKey};
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 1024).unwrap();
        let public = RsaPublicKey::from(&private).to_public_key_der().unwrap();
        let (mut client, mut server) = pair().await;
        let task = tokio::spawn(async move {
            expect::<login::serverbound::Hello>(&mut server).await;
            server_send(
                &mut server,
                &login::clientbound::Hello {
                    server_id: "".into(),
                    public_key: ByteArray(public.as_bytes().to_vec()),
                    challenge: ByteArray(vec![1, 2, 3, 4]),
                    should_authenticate: false,
                },
            )
            .await;
            let key = expect::<login::serverbound::Key>(&mut server).await;
            assert_eq!(
                private
                    .decrypt(Pkcs1v15Encrypt, &key.encrypted_challenge.0)
                    .unwrap(),
                vec![1, 2, 3, 4]
            );
            let secret: [u8; 16] = private
                .decrypt(Pkcs1v15Encrypt, &key.key.0)
                .unwrap()
                .try_into()
                .unwrap();
            server.enable_encryption(&secret);
            server_send(
                &mut server,
                &login::clientbound::LoginFinished {
                    profile: login::GameProfile {
                        id: uuid::Uuid::nil(),
                        name: "Test".into(),
                        properties: vec![],
                    },
                    session_id: uuid::Uuid::nil(),
                },
            )
            .await;
            expect::<login::serverbound::LoginAcknowledged>(&mut server).await;
            expect::<config::serverbound::CustomPayload>(&mut server).await;
            expect::<config::serverbound::ClientInformation>(&mut server).await;
        });
        login(
            &mut client,
            &Account::Offline("Test".into()),
            &Cookies::default(),
        )
        .await
        .unwrap();
        task.await.unwrap();
    }
    #[test]
    fn hidden_chat_receipts_are_bounded_and_acknowledged() {
        let mut receipts = ChatReceipts::default();
        for i in 0..65 {
            let mut body = vec![];
            rapidbot_buf::VarInt(i).encode(&mut body);
            uuid::Uuid::nil().encode(&mut body);
            rapidbot_buf::VarInt(i).encode(&mut body);
            true.encode(&mut body);
            body.extend_from_slice(&[i as u8; 256]);
            assert_eq!(
                receipts.receive(&body).unwrap(),
                if i == 64 { Some(65) } else { None }
            );
        }
        assert_eq!(receipts.pending, 0);
        assert!(receipts.receive(&[]).is_err());
    }
}
