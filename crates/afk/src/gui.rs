//! Lightweight event-driven Windows UI. Network/authentication never run on the UI thread.
#![allow(unsafe_op_in_unsafe_fn)]
mod uptime;
use rapidbot_auth::{AccountStore, MinecraftAccount, StoredAccount};
use std::{
    os::windows::ffi::OsStrExt,
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        LibraryLoader::*,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::CF_UNICODETEXT,
    },
    UI::{Input::KeyboardAndMouse::EnableWindow, Shell::ShellExecuteW, WindowsAndMessaging::*},
};

const LOGIN: usize = 101;
const COPY: usize = 105;
const DELETE: usize = 106;
const CLEAN_LOGS: usize = 108;
const OPEN_LOGS: usize = 109;
const DELETE_REQUEST: u32 = WM_APP + 2;
const LIST_PRESS: u32 = WM_APP + 3;
const LIST_DRAG: u32 = WM_APP + 4;
const LIST_RELEASE: u32 = WM_APP + 5;
const HOLD_TIMER: usize = 1;
const HOLD_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
const START: usize = 102;
const TOGGLE_LOG: usize = 107;
const START_ALL: usize = 104;
const ACCOUNTS: usize = 103;
const WAKE: u32 = WM_APP + 1;
const MAX_LOG_LINES: usize = 1_000;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let text = wide(text);
    let memory = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(text.as_slice()));
    if memory.is_null() {
        return;
    }
    let buffer = GlobalLock(memory).cast::<u16>();
    if buffer.is_null() {
        GlobalFree(memory);
        return;
    }
    std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
    GlobalUnlock(memory);

    let mut copied = false;
    if OpenClipboard(hwnd) != 0 {
        copied =
            EmptyClipboard() != 0 && !SetClipboardData(u32::from(CF_UNICODETEXT), memory).is_null();
        CloseClipboard();
    }
    if !copied {
        GlobalFree(memory);
    }
}
fn target(host: &str, port: &str) -> Result<String, String> {
    let host = host.trim();
    let port = port
        .trim()
        .parse::<u16>()
        .map_err(|_| "포트는 1~65535 사이의 숫자")?;
    if port == 0 {
        return Err("포트는 1~65535 사이의 숫자".into());
    }
    if host.is_empty() || host.contains(['/', '\\']) || host.chars().any(char::is_whitespace) {
        return Err("서버 주소에 호스트 이름 또는 IP 입력".into());
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        bare.parse::<std::net::Ipv6Addr>()
            .map_err(|_| "포트는 포트 입력란에 입력")?;
        Ok(format!("[{bare}]:{port}"))
    } else {
        Ok(format!("{host}:{port}"))
    }
}

fn parse_server(address: &str) -> Result<SavedServer, String> {
    let address = address.trim();
    let invalid = "서버 주소를 주소:포트 형식으로 입력하세요. IPv6는 [주소]:포트를 사용하세요.";
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']').ok_or(invalid)?;
        host.parse::<std::net::Ipv6Addr>().map_err(|_| invalid)?;
        let port = if suffix.is_empty() {
            "25565"
        } else {
            suffix.strip_prefix(':').ok_or(invalid)?
        };
        (host, port)
    } else if address.parse::<std::net::Ipv6Addr>().is_ok() {
        (address, "25565")
    } else {
        address.rsplit_once(':').unwrap_or((address, "25565"))
    };
    if host.contains(['[', ']']) || port.is_empty() || !port.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid.into());
    }
    target(host, port)?;
    Ok(SavedServer {
        host: host.into(),
        port: port.into(),
    })
}

fn server_target(address: &str) -> Result<String, String> {
    let server = parse_server(address)?;
    target(&server.host, &server.port)
}

enum Event {
    Status(usize, String),
    Log(usize, usize, String),
    Code(Option<usize>, String, String),
    Added(String, MinecraftAccount),
    LoginDone(Result<(), String>),
    Done(usize, Result<(), String>),
}
#[derive(Clone)]
struct Notify {
    tx: mpsc::Sender<Event>,
    hwnd: usize,
}
impl Notify {
    fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            unsafe {
                PostMessageW(self.hwnd as HWND, WAKE, 0, 0);
            }
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Inactive,
    Starting,
    Active,
    Stopping,
    Error,
}
impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Inactive => "비활성화",
            Self::Starting => "연결 중",
            Self::Active => "활성화",
            Self::Stopping => "중지 중",
            Self::Error => "에러",
        }
    }
    fn color(self) -> u32 {
        match self {
            Self::Active => 0x409020,
            Self::Error => 0x3030d0,
            _ => 0x888888,
        }
    }
}
struct Job {
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    worker: tokio::task::JoinHandle<()>,
}
impl Job {
    fn stop(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
    fn finish(mut self) {
        self.stop();
        let _ = worker_runtime().block_on(self.worker);
    }
}
struct Entry {
    deleted: bool,
    profile: Option<uuid::Uuid>,
    stored: StoredAccount,
    state: State,
    status: String,
    record_logs: Arc<AtomicBool>,
    logs: std::collections::VecDeque<String>,
    log_line_count: usize,
    code: String,
    server: String,
    job: Option<Job>,
}
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct SavedServer {
    host: String,
    port: String,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CopyProfile {
    id: uuid::Uuid,
    account: uuid::Uuid,
}
impl CopyProfile {
    fn remove_entry(
        root: &std::path::Path,
        account: uuid::Uuid,
        profile: Option<uuid::Uuid>,
        has_other: bool,
    ) -> Result<(), String> {
        if let Some(profile) = profile {
            let mut copies = Self::load(root)?;
            copies.retain(|c| c.id != profile);
            Self::save(root, &copies)?;
        } else if has_other {
            let mut hidden = hidden_accounts(root)?;
            if !hidden.contains(&account) {
                hidden.push(account);
            }
            save_json(&root.join("hidden-accounts.json"), &hidden)?;
        }
        Ok(())
    }
    fn save(root: &std::path::Path, copies: &[Self]) -> Result<(), String> {
        save_json(&root.join("copies.json"), copies)
    }
    fn load(root: &std::path::Path) -> Result<Vec<Self>, String> {
        match std::fs::read(root.join("copies.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        }
    }
}
fn save_json(
    path: &std::path::Path,
    value: &(impl serde::Serialize + ?Sized),
) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temporary, bytes)
        .and_then(|_| std::fs::rename(&temporary, path))
        .map_err(|e| e.to_string())
}
#[derive(serde::Serialize)]
struct ServerLog {
    account: String,
    server: String,
    messages: Vec<String>,
}

fn save_server_logs(dir: &std::path::Path, logs: &[ServerLog]) -> Result<(), String> {
    let recorded: Vec<_> = logs.iter().filter(|log| !log.messages.is_empty()).collect();
    if recorded.is_empty() {
        return Ok(());
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    save_json(
        &dir.join(format!("{timestamp}-{}.json", uuid::Uuid::new_v4())),
        &recorded,
    )
}

fn clean_server_logs(dir: &std::path::Path) -> std::io::Result<usize> {
    use std::{fs, io::ErrorKind};

    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "로그 폴더를 확인하세요.",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    }
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some((timestamp, id)) = filename
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|stem| stem.split_once('-'))
        else {
            continue;
        };
        if timestamp.parse::<u64>().is_ok()
            && uuid::Uuid::parse_str(id).is_ok()
            && entry.file_type()?.is_file()
        {
            match fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(removed)
}
fn hidden_accounts(root: &std::path::Path) -> Result<Vec<uuid::Uuid>, String> {
    match std::fs::read(root.join("hidden-accounts.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}
fn server_key(server: &str) -> String {
    if let Ok(socket) = server.parse::<std::net::SocketAddr>() {
        return socket.to_string();
    }
    let (host, port) = server.rsplit_once(':').unwrap_or((server, "25565"));
    format!("{}:{port}", host.trim_end_matches('.').to_ascii_lowercase())
}
fn duplicate_target(entries: &[Entry], index: usize, server: &str) -> bool {
    entries.iter().enumerate().any(|(i, entry)| {
        i != index
            && entry.stored.id == entries[index].stored.id
            && entry.job.is_some()
            && server_target(&entry.server).is_ok_and(|s| server_key(&s) == server_key(server))
    })
}
type ConnectionKey = (uuid::Uuid, std::net::SocketAddr);
static CONNECTIONS: OnceLock<std::sync::Mutex<std::collections::HashSet<ConnectionKey>>> =
    OnceLock::new();
struct ConnectionReservation(ConnectionKey);
impl ConnectionReservation {
    fn acquire(account: uuid::Uuid, socket: std::net::SocketAddr) -> Result<Self, String> {
        let key = (account, socket);
        if !CONNECTIONS
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(key)
        {
            return Err("같은 계정이 이 서버에 접속 중입니다. 기존 연결을 중지하거나 다른 서버를 선택하세요.".into());
        }
        Ok(Self(key))
    }
}
impl Drop for ConnectionReservation {
    fn drop(&mut self) {
        CONNECTIONS.get().unwrap().lock().unwrap().remove(&self.0);
    }
}
impl SavedServer {
    fn load(path: &std::path::Path) -> Result<Option<Self>, String> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let server: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                target(&server.host, &server.port)?;
                Ok(Some(server))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn save(&self, path: &std::path::Path) -> Result<(), String> {
        target(&self.host, &self.port)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result =
            std::fs::write(&temporary, bytes).and_then(|_| std::fs::rename(&temporary, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.map_err(|e| e.to_string())
    }
}
impl Entry {
    fn display_name(&self) -> String {
        match self.profile {
            Some(id) => format!(
                "{} (복사 {})",
                self.stored.name,
                &id.simple().to_string()[..6]
            ),
            None => self.stored.name.clone(),
        }
    }
    fn prepare_saved_start(&mut self, path: &std::path::Path) -> Result<Option<String>, String> {
        if self.job.is_some() {
            return Ok(None);
        }
        let Some(saved) = SavedServer::load(path)? else {
            self.status = "마지막 접속 서버가 없어 전체 실행에서 제외".into();
            return Ok(None);
        };
        let server = target(&saved.host, &saved.port)?;
        self.server = server.clone();
        Ok(Some(server))
    }
    fn server_path(&self) -> Result<std::path::PathBuf, String> {
        Ok(store()?.root().join(format!(
            "server-{}.json",
            self.profile.unwrap_or(self.stored.id)
        )))
    }
    fn restore(stored: StoredAccount) -> Self {
        Self::restore_profile(stored, None)
    }
    fn restore_profile(stored: StoredAccount, profile: Option<uuid::Uuid>) -> Self {
        let mut entry = Self::new(stored);
        entry.profile = profile;
        match entry
            .server_path()
            .and_then(|path| SavedServer::load(&path))
        {
            Ok(Some(server)) => {
                entry.server = target(&server.host, &server.port).expect("validated saved server");
                entry.status = "마지막 접속 서버를 불러왔습니다. 실행 버튼으로 접속하세요.".into();
            }
            Ok(None) => {}
            Err(e) => entry.status = format!("서버 주소 불러오기 오류: {e}"),
        }
        entry
    }
    fn remember_server(&self) -> Result<(), String> {
        parse_server(&self.server)?.save(&self.server_path()?)
    }
    fn new(stored: StoredAccount) -> Self {
        Self {
            deleted: false,
            profile: None,
            stored,
            state: State::Inactive,
            status: "실행할 서버를 입력".into(),
            record_logs: Arc::default(),
            logs: Default::default(),
            log_line_count: 0,
            code: String::new(),
            server: String::new(),
            job: None,
        }
    }
    fn update_status(&mut self, status: String) {
        if self.state == State::Stopping {
            return;
        }
        self.state = if status == rapidbot_afk::CONNECTED_STATUS {
            State::Active
        } else {
            State::Starting
        };
        self.status = status;
        self.code.clear();
    }
    fn append_log(&mut self, message: &str) {
        if self.state != State::Active {
            return;
        }
        for line in message.lines() {
            self.logs.push_back(line.chars().take(2048).collect());
            self.log_line_count += 1;
            if self.logs.len() > MAX_LOG_LINES {
                self.logs.pop_front();
            }
        }
    }
    fn status_text(&self) -> String {
        use std::fmt::Write;

        let mut text = self.status.clone();
        let first = self.log_line_count - self.logs.len() + 1;
        for (number, line) in (first..).zip(&self.logs) {
            write!(text, "\r\n{number}. {line}").unwrap();
        }
        text
    }
    fn done(&mut self, result: Result<(), String>) {
        let stopped = self.state == State::Stopping;
        match result {
            Ok(()) => {
                self.state = State::Inactive;
                self.status = "중지됨".into();
            }
            Err(_) if stopped => {
                self.state = State::Inactive;
                self.status = "중지됨".into();
            }
            Err(e) => {
                self.state = State::Error;
                self.status = format!("에러: {e}");
            }
        }
        self.code.clear();
    }
}
fn data_dir() -> Result<std::path::PathBuf, String> {
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or("LOCALAPPDATA를 찾지 못함")?
        .join("RapidbotAfk"))
}
fn log_dir() -> Result<std::path::PathBuf, String> {
    Ok(data_dir()?.join("logs"))
}
fn store() -> Result<AccountStore, String> {
    AccountStore::open(data_dir()?.join("accounts")).map_err(|e| e.to_string())
}
async fn authenticate(
    alias: &str,
    index: Option<usize>,
    notify: &Notify,
) -> Result<MinecraftAccount, String> {
    // Copies share the encrypted token cache; serialize refreshes for each alias.
    static LOCKS: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    > = OnceLock::new();
    let lock = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(alias.to_owned())
        .or_default()
        .clone();
    let _guard = lock.lock().await;
    let store = store()?;
    let mut auth = store.authenticator(alias).map_err(|e| e.to_string())?;
    if let Ok(id) = std::env::var("RAPIDBOT_CLIENT_ID")
        && !id.eq_ignore_ascii_case(rapidbot_auth::titles::MINECRAFT_NINTENDO_SWITCH)
    {
        auth = auth.with_client_id(id);
    }
    auth.login(|c| {
        notify.send(Event::Code(
            index,
            c.verification_uri.clone(),
            c.user_code.clone(),
        ))
    })
    .await
    .map_err(|e| e.to_string())
}
fn worker_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("account runtime")
    })
}

fn spawn_job<F, Fut>(f: F, done: impl FnOnce(Result<(), String>) + Send + 'static) -> Job
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker = worker_runtime().spawn(async move {
        let result = tokio::select! { biased; _ = rx => Ok(()), result = f() => result };
        done(result);
    });
    Job {
        cancel: Some(tx),
        worker,
    }
}
struct Ui {
    uptime: uptime::Shared,
    uptime_label: HWND,
    last_checkpoint: std::time::Instant,
    order: Vec<usize>,
    drag: Option<ListDrag>,
    server: HWND,
    login: HWND,
    copy: HWND,
    delete: HWND,
    start: HWND,
    toggle_log: HWND,
    start_all: HWND,
    account_label: HWND,
    server_label: HWND,
    status: HWND,
    code: HWND,
    list: HWND,
    login_status: HWND,
    font: HFONT,
    rx: mpsc::Receiver<Event>,
    notify: Notify,
    entries: Vec<Entry>,
    server_logs: Vec<ServerLog>,
    selected: Option<usize>,
    login_job: Option<Job>,
}
struct ListDrag {
    entry: usize,
    pressed: std::time::Instant,
    active: bool,
    original: Vec<usize>,
}
impl ListDrag {
    fn activate(&mut self, now: std::time::Instant) -> bool {
        self.active |= now.saturating_duration_since(self.pressed) >= HOLD_DELAY;
        self.active
    }
}
fn restore_order(entries: &[Entry], saved: &[uuid::Uuid]) -> Vec<usize> {
    let mut order: Vec<_> = (0..entries.len())
        .filter(|&i| !entries[i].deleted)
        .collect();
    order.sort_by_key(|&i| {
        saved
            .iter()
            .position(|id| *id == entries[i].profile.unwrap_or(entries[i].stored.id))
            .unwrap_or(usize::MAX)
    });
    order
}
fn move_entry(order: &mut Vec<usize>, entry: usize, destination: usize) {
    if destination >= order.len() {
        return;
    }
    if let Some(source) = order.iter().position(|&i| i == entry) {
        order.remove(source);
        order.insert(destination, entry);
    }
}
unsafe fn set(hwnd: HWND, s: &str) {
    SetWindowTextW(hwnd, wide(s).as_ptr());
}
unsafe fn text(hwnd: HWND) -> String {
    let mut b = vec![0u16; (GetWindowTextLengthW(hwnd) + 1) as usize];
    let n = GetWindowTextW(hwnd, b.as_mut_ptr(), b.len() as i32);
    String::from_utf16_lossy(&b[..n as usize])
}
unsafe fn control(
    parent: HWND,
    class: &str,
    label: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    style: u32,
    id: usize,
    font: HFONT,
) -> HWND {
    let hwnd = CreateWindowExW(
        0,
        wide(class).as_ptr(),
        wide(label).as_ptr(),
        WS_CHILD | WS_VISIBLE | style,
        x,
        y,
        w,
        h,
        parent,
        id as HMENU,
        GetModuleHandleW(null_mut()),
        null_mut(),
    );
    SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
    if class == "BUTTON" {
        windows_sys::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(button_focus_proc), 1, 0);
        SendMessageW(hwnd, WM_UPDATEUISTATE, HIDE_BUTTON_FOCUS, 0);
    }
    hwnd
}

const HIDE_BUTTON_FOCUS: WPARAM = UIS_SET as WPARAM | ((UISF_HIDEFOCUS as WPARAM) << 16);

unsafe extern "system" fn button_focus_proc(
    hwnd: HWND,
    msg: u32,
    mut w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    use windows_sys::Win32::UI::Shell::DefSubclassProc;

    if msg == WM_UPDATEUISTATE && w as u16 == UIS_CLEAR as u16 {
        // Preserve updates to keyboard accelerator cues.
        w &= !((UISF_HIDEFOCUS as WPARAM) << 16);
    }
    let result = DefSubclassProc(hwnd, msg, w, l);
    if msg == WM_UPDATEUISTATE && w as u16 == UIS_INITIALIZE as u16 {
        DefSubclassProc(hwnd, WM_UPDATEUISTATE, HIDE_BUTTON_FOCUS, 0);
    }
    result
}

impl Ui {
    unsafe fn refresh_uptime(&self) {
        let label = if self.selected.is_some() {
            self.uptime.lock().unwrap().label(&text(self.server))
        } else {
            String::new()
        };
        if text(self.uptime_label) != label {
            set(self.uptime_label, &label);
        }
    }
    fn save_order(&self) -> Result<(), String> {
        let ids: Vec<_> = self
            .order
            .iter()
            .map(|&i| self.entries[i].profile.unwrap_or(self.entries[i].stored.id))
            .collect();
        save_json(&store()?.root().join("account-order.json"), &ids)
    }
    unsafe fn rebuild_list(&self) {
        let top = SendMessageW(self.list, LB_GETTOPINDEX, 0, 0);
        SendMessageW(self.list, WM_SETREDRAW, 0, 0);
        SendMessageW(self.list, LB_RESETCONTENT, 0, 0);
        for &i in &self.order {
            SendMessageW(
                self.list,
                LB_ADDSTRING,
                0,
                wide(&self.entries[i].display_name()).as_ptr() as isize,
            );
        }
        if let Some(row) = self
            .selected
            .and_then(|i| self.order.iter().position(|&j| j == i))
        {
            SendMessageW(self.list, LB_SETCURSEL, row, 0);
        }
        SendMessageW(self.list, LB_SETTOPINDEX, top as usize, 0);
        SendMessageW(self.list, WM_SETREDRAW, 1, 0);
        InvalidateRect(self.list, null_mut(), 1);
    }
    unsafe fn begin_drag(&mut self, point: LPARAM) -> bool {
        let hit = SendMessageW(self.list, LB_ITEMFROMPOINT, 0, point) as usize;
        if hit >> 16 != 0 {
            return false;
        }
        let Some(&entry) = self.order.get(hit & 0xffff) else {
            return false;
        };
        self.select(entry);
        self.drag = Some(ListDrag {
            entry,
            pressed: std::time::Instant::now(),
            active: false,
            original: self.order.clone(),
        });
        true
    }
    unsafe fn update_drag(&mut self) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        if !drag.activate(std::time::Instant::now()) {
            return;
        }
        let entry = drag.entry;
        let mut point: POINT = std::mem::zeroed();
        GetCursorPos(&mut point);
        ScreenToClient(self.list, &mut point);
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(self.list, &mut rect);
        let top = SendMessageW(self.list, LB_GETTOPINDEX, 0, 0) as usize;
        if point.y < 0 {
            SendMessageW(self.list, LB_SETTOPINDEX, top.saturating_sub(1), 0);
        } else if point.y >= rect.bottom {
            SendMessageW(
                self.list,
                LB_SETTOPINDEX,
                (top + 1).min(self.order.len().saturating_sub(1)),
                0,
            );
        }
        let x = point.x.clamp(0, rect.right.saturating_sub(1));
        let y = point.y.clamp(0, rect.bottom.saturating_sub(1));
        let hit = SendMessageW(self.list, LB_ITEMFROMPOINT, 0, ((y << 16) | x) as isize) as usize
            & 0xffff;
        if hit < self.order.len() && self.order[hit] != entry {
            move_entry(&mut self.order, entry, hit);
            self.rebuild_list();
        }
        SetCursor(LoadCursorW(null_mut(), IDC_SIZEALL));
        set(
            self.account_label,
            &format!("{} · 순서 조절 중", self.entries[entry].display_name()),
        );
    }
    unsafe fn finish_drag(&mut self, cancel: bool) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if cancel {
            // Account additions can arrive while the mouse is held.
            let additions: Vec<_> = self
                .order
                .iter()
                .copied()
                .filter(|i| !drag.original.contains(i))
                .collect();
            self.order = drag
                .original
                .into_iter()
                .filter(|&i| !self.entries[i].deleted)
                .collect();
            self.order.extend(additions);
            self.rebuild_list();
        } else if drag.active && self.order != drag.original {
            if let Err(error) = self.save_order() {
                set(self.login_status, &format!("계정 순서 저장 오류: {error}"));
            }
        }
        SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
        self.refresh();
    }
    unsafe fn refresh(&self) {
        self.refresh_uptime();
        ShowWindow(
            self.start_all,
            if self.entries.iter().all(|e| e.deleted) {
                SW_HIDE
            } else {
                SW_SHOW
            },
        );
        EnableWindow(
            self.start_all,
            i32::from(self.entries.iter().any(|e| !e.deleted && e.job.is_none())),
        );
        let entry = self.selected.and_then(|i| self.entries.get(i));
        EnableWindow(self.copy, i32::from(entry.is_some()));
        EnableWindow(self.delete, i32::from(entry.is_some()));
        for control in [self.server, self.start, self.toggle_log, self.server_label] {
            ShowWindow(control, if entry.is_some() { SW_SHOW } else { SW_HIDE });
        }
        if let Some(e) = entry {
            set(
                self.account_label,
                &format!("{} · {}", e.display_name(), e.state.label()),
            );
            let status_text = e.status_text();
            if text(self.status) != status_text {
                set(self.status, &status_text);
                SendMessageW(self.status, WM_VSCROLL, SB_BOTTOM as usize, 0);
            }
            set(self.code, &e.code);
            set(self.start, if e.job.is_some() { "중지" } else { "실행" });
            set(
                self.toggle_log,
                if e.record_logs.load(Ordering::Relaxed) {
                    "로그 기록 ON"
                } else {
                    "로그 기록 OFF"
                },
            );
            EnableWindow(self.start, i32::from(e.state != State::Stopping));
            EnableWindow(self.server, i32::from(e.job.is_none()));
        } else {
            set(self.account_label, "계정 추가 버튼으로 시작");
            set(self.status, "");
            set(self.code, "");
        }
        set(
            self.login,
            if self.login_job.is_some() {
                "계정 추가 취소"
            } else {
                "+ 계정 추가"
            },
        );
        InvalidateRect(self.list, null_mut(), 1);
    }
    unsafe fn select(&mut self, index: usize) {
        if let Some(i) = self.selected {
            self.entries[i].server = text(self.server);
        }
        self.selected = self
            .entries
            .get(index)
            .filter(|e| !e.deleted)
            .map(|_| index);
        if let Some(i) = self.selected {
            set(self.server, &self.entries[i].server);
            let row = self.order.iter().position(|&j| j == i).unwrap();
            SendMessageW(self.list, LB_SETCURSEL, row, 0);
        }
        self.refresh();
    }
    unsafe fn login(&mut self) {
        if let Some(job) = &mut self.login_job {
            job.stop();
            set(self.login_status, "계정 추가 취소 중...");
            return;
        }
        set(self.login_status, "Microsoft 로그인을 준비하는 중...");
        let notify = self.notify.clone();
        let done = notify.clone();
        let alias = format!("account-{}", uuid::Uuid::new_v4());
        self.login_job = Some(spawn_job(
            async move || {
                let account = authenticate(&alias, None, &notify).await?;
                notify.send(Event::Added(alias, account));
                Ok(())
            },
            move |r| done.send(Event::LoginDone(r)),
        ));
        self.refresh();
    }
    unsafe fn copy_account(&mut self) {
        let Some(i) = self.selected else {
            return;
        };
        let profile = CopyProfile {
            id: uuid::Uuid::new_v4(),
            account: self.entries[i].stored.id,
        };
        let result = store().and_then(|s| {
            let mut copies = CopyProfile::load(s.root())?;
            copies.push(profile.clone());
            let bytes = serde_json::to_vec_pretty(&copies).map_err(|e| e.to_string())?;
            let path = s.root().join("copies.json");
            let temporary = s.root().join("copies.tmp");
            std::fs::write(&temporary, bytes)
                .and_then(|_| std::fs::rename(&temporary, path))
                .map_err(|e| e.to_string())
        });
        if let Err(error) = result {
            set(self.login_status, &format!("계정 복사 저장 오류: {error}"));
            return;
        }
        let mut copy = Entry::new(self.entries[i].stored.clone());
        copy.profile = Some(profile.id);
        copy.status = "복사한 계정으로 접속할 다른 서버를 입력하세요.".into();
        SendMessageW(
            self.list,
            LB_ADDSTRING,
            0,
            wide(&copy.display_name()).as_ptr() as isize,
        );
        self.entries.push(copy);
        self.order.push(self.entries.len() - 1);
        self.select(self.entries.len() - 1);
    }
    unsafe fn delete_account(&mut self) {
        let Some(i) = self.selected else {
            return;
        };
        // Keep indices stable: queued worker events must never target another entry.
        if let Some(job) = self.entries[i].job.take() {
            job.finish();
        }
        let result = store().and_then(|s| {
            let entry = &self.entries[i];
            let has_other = self
                .entries
                .iter()
                .enumerate()
                .any(|(j, e)| j != i && !e.deleted && e.stored.id == entry.stored.id);
            CopyProfile::remove_entry(s.root(), entry.stored.id, entry.profile, has_other)?;
            if !has_other {
                // remove() can report keyring cleanup failure after removing the index.
                if let Err(error) = s.remove(&entry.stored.alias) {
                    if s.list()
                        .map_err(|e| e.to_string())?
                        .iter()
                        .any(|a| a.alias == entry.stored.alias)
                    {
                        return Err(error.to_string());
                    }
                    set(
                        self.login_status,
                        &format!("계정 삭제됨 · 인증 키 정리 오류: {error}"),
                    );
                }
            }
            if let Ok(path) = entry.server_path() {
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        });
        if let Err(error) = result {
            self.entries[i].done(Ok(()));
            set(self.login_status, &format!("계정 삭제 오류: {error}"));
            self.refresh();
            return;
        }
        let row = self.order.iter().position(|&j| j == i).unwrap();
        self.order.remove(row);
        self.entries[i].deleted = true;
        self.selected = None;
        SendMessageW(self.list, LB_DELETESTRING, row, 0);
        let next = self.order.first().copied().unwrap_or(usize::MAX);
        self.select(next);
    }
    unsafe fn toggle_log(&mut self) {
        if let Some(i) = self.selected {
            self.entries[i]
                .record_logs
                .fetch_xor(true, Ordering::Relaxed);
            self.refresh();
        }
    }
    unsafe fn clean_logs(&self, hwnd: HWND) {
        if MessageBoxW(
            hwnd,
            wide("이전에 저장한 로그 파일을 모두 삭제할까요?").as_ptr(),
            wide("로그 파일 정리").as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) != IDYES
        {
            return;
        }
        let message = match log_dir()
            .and_then(|dir| clean_server_logs(&dir).map_err(|error| error.to_string()))
        {
            Ok(0) => "삭제할 로그 파일이 없습니다.".into(),
            Ok(count) => format!("로그 파일 {count}개를 삭제했습니다."),
            Err(error) => format!("로그 파일 정리 오류: {error}"),
        };
        set(self.login_status, &message);
    }
    unsafe fn open_logs(&self, hwnd: HWND) {
        let dir = match log_dir().and_then(|dir| {
            std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
            Ok(dir)
        }) {
            Ok(dir) => dir,
            Err(error) => {
                set(self.login_status, &format!("로그 폴더 열기 오류: {error}"));
                return;
            }
        };
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = ShellExecuteW(
            hwnd,
            wide("explore").as_ptr(),
            path.as_ptr(),
            null_mut(),
            null_mut(),
            SW_SHOWNORMAL,
        ) as isize;
        if result <= 32 {
            set(
                self.login_status,
                &format!("로그 폴더 열기 오류 (코드 {result})"),
            );
        }
    }
    unsafe fn start(&mut self) {
        let Some(i) = self.selected else {
            return;
        };
        let e = &mut self.entries[i];
        if let Some(job) = &mut e.job {
            job.stop();
            e.state = State::Stopping;
            e.status = "연결을 종료하는 중...".into();
            self.refresh();
            return;
        }
        let server = match server_target(&text(self.server)) {
            Ok(s) => s,
            Err(error) => {
                e.state = State::Error;
                e.status = error;
                self.refresh();
                return;
            }
        };
        e.server = text(self.server);
        self.launch(i, server);
        self.refresh();
    }
    unsafe fn start_all(&mut self) {
        let mut started = 0;
        let mut skipped = 0;
        let mut errors = 0;
        for i in self.order.clone() {
            let e = &mut self.entries[i];
            if e.deleted {
                continue;
            }
            if e.job.is_some() {
                skipped += 1;
                continue;
            }
            let result = e
                .server_path()
                .and_then(|path| e.prepare_saved_start(&path));
            match result {
                Ok(Some(server)) => {
                    if self.launch(i, server) {
                        started += 1;
                    } else {
                        errors += 1;
                    }
                }
                Ok(None) => skipped += 1,
                Err(error) => {
                    e.state = State::Error;
                    e.status = format!("마지막 접속 서버 불러오기 오류: {error}");
                    errors += 1;
                }
            }
        }
        if let Some(i) = self.selected {
            if self.entries[i].job.is_some() {
                set(self.server, &self.entries[i].server);
            }
        }
        if self.login_job.is_none() {
            set(
                self.login_status,
                &format!("{started}개 접속 / {skipped}개 제외 / {errors}개 오류"),
            );
        }
        self.refresh();
    }
    fn launch(&mut self, i: usize, server: String) -> bool {
        if duplicate_target(&self.entries, i, &server) {
            self.entries[i].state = State::Error;
            self.entries[i].status = "같은 계정이 이 서버에 접속 중입니다. 다른 서버를 입력하거나 기존 연결을 중지하세요.".into();
            return false;
        }
        let e = &mut self.entries[i];
        if e.job.is_some() {
            return false;
        }
        e.state = State::Starting;
        e.status = "저장된 계정으로 인증 중...".into();
        e.logs.clear();
        e.log_line_count = 0;
        e.code.clear();
        let alias = e.stored.alias.clone();
        let expected = e.stored.id;
        let record_logs = Arc::clone(&e.record_logs);
        let log_index = self.server_logs.len();
        self.server_logs.push(ServerLog {
            account: e.display_name(),
            server: server.clone(),
            messages: Vec::new(),
        });
        let uptime = self.uptime.clone();
        let notify = self.notify.clone();
        let done = notify.clone();
        e.job = Some(spawn_job(
            async move || {
                let connection_time = uptime::Connection::new(uptime, i, &server);
                let address = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    rapidbot_connect::address::resolve(&server),
                )
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
                let _reservation = ConnectionReservation::acquire(expected, address.socket)?;
                let account = authenticate(&alias, Some(i), &notify).await?;
                if account.id != expected {
                    return Err("선택한 계정과 로그인한 계정이 다릅니다. 선택한 계정으로 다시 로그인하세요.".into());
                }
                let account = rapidbot_afk::Account::Online(account);
                rapidbot_afk::run_with_logs(
                    &server,
                    &account,
                    false,
                    |s| {
                        connection_time.status(s);
                        notify.send(Event::Status(i, s.into()))
                    },
                    |s| {
                        if record_logs.load(Ordering::Relaxed) {
                            notify.send(Event::Log(i, log_index, s.into()));
                        }
                    },
                )
                .await
                .map_err(|e| e.to_string())
            },
            move |r| done.send(Event::Done(i, r)),
        ));
        true
    }
    unsafe fn events(&mut self, limit: usize) {
        let mut changed = false;
        for _ in 0..limit {
            let Ok(event) = self.rx.try_recv() else { break };
            changed = true;
            let index = match &event {
                Event::Status(i, _) | Event::Done(i, _) | Event::Code(Some(i), _, _) => Some(*i),
                _ => None,
            };
            if index.is_some_and(|i| self.entries[i].deleted) {
                continue;
            }
            match event {
                Event::Log(i, log_index, message) => {
                    if !self.entries[i].deleted {
                        self.entries[i].append_log(&message);
                    }
                    self.server_logs[log_index].messages.push(message);
                }
                Event::Status(i, s) => {
                    let e = &mut self.entries[i];
                    if s == rapidbot_afk::CONNECTED_STATUS {
                        if let Err(error) = e.remember_server() {
                            set(
                                self.login_status,
                                &format!("{}: 서버 주소 저장 오류: {error}", e.stored.name),
                            );
                        }
                    }
                    e.update_status(s);
                }
                Event::Code(index, url, code) => {
                    let message = format!("인증 코드: {code}\r\n{url}");
                    if let Some(i) = index {
                        if self.entries[i].state == State::Stopping {
                            continue;
                        }
                        self.entries[i].status =
                            "브라우저에서 선택한 Microsoft 계정으로 로그인하세요.".into();
                        self.entries[i].code = message;
                    } else {
                        copy_to_clipboard(self.notify.hwnd as HWND, &code);
                        set(self.login_status, &message);
                    }
                    if url.starts_with("https://") {
                        ShellExecuteW(
                            null_mut(),
                            wide("open").as_ptr(),
                            wide(&url).as_ptr(),
                            null_mut(),
                            null_mut(),
                            SW_SHOWNORMAL,
                        );
                    }
                }
                Event::Added(alias, account) => {
                    // Only this UI thread writes the account index. Parallel sessions only refresh their own caches.
                    if let Some(i) = self
                        .entries
                        .iter()
                        .position(|e| !e.deleted && e.stored.id == account.id)
                    {
                        set(self.login_status, "이미 등록된 계정입니다.");
                        self.select(i);
                        let _ = store().and_then(|s| s.remove(&alias).map_err(|e| e.to_string()));
                    } else {
                        match store().and_then(|s| {
                            let mut hidden = hidden_accounts(s.root())?;
                            hidden.retain(|id| *id != account.id);
                            save_json(&s.root().join("hidden-accounts.json"), &hidden)?;
                            s.remember(&alias, &account).map_err(|e| e.to_string())?;
                            s.list().map_err(|e| e.to_string())
                        }) {
                            Ok(list) => {
                                if let Some(stored) = list.into_iter().find(|s| s.alias == alias) {
                                    SendMessageW(
                                        self.list,
                                        LB_ADDSTRING,
                                        0,
                                        wide(&stored.name).as_ptr() as isize,
                                    );
                                    self.entries.push(Entry::restore(stored));
                                    self.order.push(self.entries.len() - 1);
                                    self.select(self.entries.len() - 1);
                                    set(self.login_status, "계정이 추가되었습니다.");
                                }
                            }
                            Err(e) => set(self.login_status, &format!("계정 저장 오류: {e}")),
                        }
                    }
                }
                Event::LoginDone(result) => {
                    if let Some(job) = self.login_job.take() {
                        job.finish();
                    }
                    if let Err(e) = result {
                        set(self.login_status, &format!("로그인 오류: {e}"));
                    } else if text(self.login_status).contains("취소 중") {
                        set(self.login_status, "계정 추가를 취소함");
                    }
                }
                Event::Done(i, result) => {
                    let e = &mut self.entries[i];
                    if let Some(job) = e.job.take() {
                        job.finish();
                    }
                    e.done(result);
                }
            }
        }
        if changed {
            self.refresh();
        }
    }
    fn stop_all(&mut self) {
        if let Some(job) = &mut self.login_job {
            job.stop();
        }
        for e in &mut self.entries {
            if let Some(job) = &mut e.job {
                job.stop();
            }
        }
    }
    unsafe fn draw(&self, draw: &windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT) {
        let Some(e) = self
            .order
            .get(draw.itemID as usize)
            .map(|&i| &self.entries[i])
        else {
            return;
        };
        let selected = draw.itemState & windows_sys::Win32::UI::Controls::ODS_SELECTED != 0;
        FillRect(draw.hDC, &draw.rcItem, GetSysColorBrush(COLOR_WINDOW));
        if selected {
            FrameRect(draw.hDC, &draw.rcItem, GetSysColorBrush(COLOR_HIGHLIGHT));
        }
        let brush = CreateSolidBrush(e.state.color());
        let old_brush = SelectObject(draw.hDC, brush);
        let old_pen = SelectObject(draw.hDC, GetStockObject(NULL_PEN));
        let r = draw.rcItem;
        let y = (r.top + r.bottom) / 2;
        Ellipse(draw.hDC, r.left + 8, y - 10, r.left + 28, y + 10);
        SelectObject(draw.hDC, old_pen);
        SelectObject(draw.hDC, old_brush);
        DeleteObject(brush);
        SetBkMode(draw.hDC, TRANSPARENT as i32);
        SetTextColor(draw.hDC, GetSysColor(COLOR_WINDOWTEXT));
        let old_font = SelectObject(draw.hDC, self.font);
        let mut rect = RECT {
            left: r.left + 38,
            top: r.top,
            right: r.right - 6,
            bottom: r.bottom,
        };
        let label = wide(&format!("{} · {}", e.display_name(), e.state.label()));
        DrawTextW(
            draw.hDC,
            label.as_ptr(),
            -1,
            &mut rect,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(draw.hDC, old_font);
        if draw.itemState & windows_sys::Win32::UI::Controls::ODS_FOCUS != 0 {
            let mut focus = draw.rcItem;
            if selected {
                InflateRect(&mut focus, -2, -2);
            }
            DrawFocusRect(draw.hDC, &focus);
        }
    }
}
unsafe extern "system" fn account_list_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE},
        Shell::DefSubclassProc,
    };
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
            if SendMessageW(GetParent(hwnd), LIST_PRESS, 0, l) != 0 {
                SetCapture(hwnd);
                SetTimer(hwnd, HOLD_TIMER, 50, None);
            }
            return 0;
        }
        WM_TIMER if w == HOLD_TIMER => {
            if GetCapture() == hwnd {
                SendMessageW(GetParent(hwnd), LIST_DRAG, 0, 0);
            }
            return 0;
        }
        WM_MOUSEMOVE if GetCapture() == hwnd => {
            SendMessageW(GetParent(hwnd), LIST_DRAG, 0, 0);
            return 0;
        }
        WM_LBUTTONUP => {
            KillTimer(hwnd, HOLD_TIMER);
            SendMessageW(GetParent(hwnd), LIST_RELEASE, 0, 0);
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            return 0;
        }
        WM_CAPTURECHANGED | WM_CANCELMODE | WM_KILLFOCUS => {
            KillTimer(hwnd, HOLD_TIMER);
            SendMessageW(GetParent(hwnd), LIST_RELEASE, 1, 0);
            if msg != WM_CAPTURECHANGED && GetCapture() == hwnd {
                ReleaseCapture();
            }
        }
        WM_KEYDOWN if w == VK_ESCAPE as usize && GetCapture() == hwnd => {
            KillTimer(hwnd, HOLD_TIMER);
            SendMessageW(GetParent(hwnd), LIST_RELEASE, 1, 0);
            ReleaseCapture();
            return 0;
        }
        WM_KEYDOWN if GetCapture() == hwnd => {
            return 0;
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, HOLD_TIMER);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, w, l)
}
unsafe extern "system" fn delete_button_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{GetCapture, GetKeyState, VK_SHIFT},
        Shell::DefSubclassProc,
    };
    let mut rect: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rect);
    let x = (l as u16) as i16 as i32;
    let y = ((l >> 16) as u16) as i16 as i32;
    let delete = msg == WM_LBUTTONUP
        && GetCapture() == hwnd
        && GetKeyState(VK_SHIFT as i32) < 0
        && x >= 0
        && y >= 0
        && x < rect.right
        && y < rect.bottom;
    // Ordinary BN_CLICKED (including keyboard activation) is deliberately ignored.
    let result = DefSubclassProc(hwnd, msg, w, l);
    if delete {
        SendMessageW(GetParent(hwnd), DELETE_REQUEST, 0, 0);
    }
    result
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
    if !ptr.is_null() {
        let ui = &mut *ptr;
        match msg {
            WM_TIMER if w == 2 => {
                if ui.last_checkpoint.elapsed() >= std::time::Duration::from_secs(30) {
                    ui.uptime.lock().unwrap().checkpoint();
                    ui.last_checkpoint = std::time::Instant::now();
                }
                ui.refresh_uptime();
                return 0;
            }
            WM_COMMAND => {
                match w & 0xffff {
                    201 if (w >> 16) as u32 == EN_CHANGE => ui.refresh_uptime(),
                    LOGIN => ui.login(),
                    COPY => ui.copy_account(),
                    START => ui.start(),
                    TOGGLE_LOG => ui.toggle_log(),
                    CLEAN_LOGS => ui.clean_logs(hwnd),
                    OPEN_LOGS => ui.open_logs(hwnd),
                    START_ALL => ui.start_all(),
                    ACCOUNTS if (w >> 16) as u32 == LBN_SELCHANGE => {
                        let i = SendMessageW(ui.list, LB_GETCURSEL, 0, 0);
                        if i >= 0 {
                            if let Some(&index) = ui.order.get(i as usize) {
                                ui.select(index);
                            }
                        }
                    }
                    _ => {}
                }
                return 0;
            }
            WM_DRAWITEM if w == ACCOUNTS => {
                ui.draw(&*(l as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT));
                return 1;
            }
            WAKE => {
                ui.events(256);
                return 0;
            }
            DELETE_REQUEST => {
                ui.delete_account();
                return 0;
            }
            LIST_PRESS => {
                return i32::from(ui.begin_drag(l)) as isize;
            }
            LIST_DRAG => {
                ui.update_drag();
                return 0;
            }
            LIST_RELEASE => {
                ui.finish_drag(w != 0);
                return 0;
            }
            WM_CLOSE => {
                ui.stop_all();
                for entry in &mut ui.entries {
                    if let Some(job) = entry.job.take() {
                        job.finish();
                    }
                }
                ui.events(usize::MAX);
                ui.uptime.lock().unwrap().checkpoint();
                if let Err(error) =
                    log_dir().and_then(|dir| save_server_logs(&dir, &ui.server_logs))
                {
                    MessageBoxW(
                        hwnd,
                        wide(&error).as_ptr(),
                        wide("로그 저장 오류").as_ptr(),
                        MB_OK | MB_ICONERROR,
                    );
                    return 0;
                }
                KillTimer(hwnd, 2);
                DestroyWindow(hwnd);
                return 0;
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, w, l)
}
pub fn run() {
    unsafe {
        let class = wide("RapidbotAfkWindow");
        let instance = GetModuleHandleW(null_mut());
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadImageW(
                instance,
                1 as *const u16,
                IMAGE_ICON,
                GetSystemMetrics(SM_CXICON),
                GetSystemMetrics(SM_CYICON),
                LR_SHARED,
            ) as HICON,
            hIconSm: LoadImageW(
                instance,
                1 as *const u16,
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_SHARED,
            ) as HICON,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as HBRUSH,
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
        const CONTENT_WIDTH: i32 = 730;
        const LOG_TOP: i32 = 196;
        const LOG_HEIGHT: i32 = 376;
        const LOG_BOTTOM: i32 = LOG_TOP + LOG_HEIGHT;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 290 + CONTENT_WIDTH + 20,
            bottom: LOG_BOTTOM + 188,
        };
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        AdjustWindowRect(&mut rect, style, 0);
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide("Rapidbot AFK").as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            wide("Malgun Gothic").as_ptr(),
        );
        control(hwnd, "STATIC", "상태", 20, 18, 245, 28, 0, 0, font);
        let list = control(
            hwnd,
            "LISTBOX",
            "",
            20,
            52,
            245,
            292,
            WS_BORDER
                | WS_TABSTOP
                | WS_VSCROLL
                | LBS_NOTIFY as u32
                | LBS_OWNERDRAWFIXED as u32
                | LBS_HASSTRINGS as u32
                | LBS_NOINTEGRALHEIGHT as u32,
            ACCOUNTS,
            font,
        );
        SendMessageW(list, LB_SETITEMHEIGHT, 0, 36);
        windows_sys::Win32::UI::Shell::SetWindowSubclass(list, Some(account_list_proc), 1, 0);
        let login = control(
            hwnd,
            "BUTTON",
            "+ 계정 추가",
            20,
            358,
            118,
            36,
            WS_TABSTOP,
            LOGIN,
            font,
        );
        let start_all = control(
            hwnd,
            "BUTTON",
            "전체 실행",
            147,
            358,
            118,
            36,
            WS_TABSTOP,
            START_ALL,
            font,
        );
        let copy = control(
            hwnd,
            "BUTTON",
            "계정 복사",
            20,
            402,
            118,
            36,
            WS_TABSTOP,
            COPY,
            font,
        );
        let delete = control(
            hwnd,
            "BUTTON",
            "계정 삭제",
            147,
            402,
            118,
            36,
            WS_TABSTOP,
            DELETE,
            font,
        );
        windows_sys::Win32::UI::Shell::SetWindowSubclass(delete, Some(delete_button_proc), 1, 0);
        control(hwnd, "STATIC", "shift+LMB", 147, 442, 118, 24, 0, 0, font);
        control(
            hwnd,
            "BUTTON",
            "로그 폴더 열기",
            20,
            470,
            118,
            36,
            WS_TABSTOP,
            OPEN_LOGS,
            font,
        );
        control(
            hwnd,
            "BUTTON",
            "로그 파일 정리",
            147,
            470,
            118,
            36,
            WS_TABSTOP,
            CLEAN_LOGS,
            font,
        );
        let account_label = control(hwnd, "STATIC", "", 290, 18, CONTENT_WIDTH, 28, 0, 0, font);
        let server_label = control(
            hwnd,
            "STATIC",
            "서버 주소 (주소:포트 · 기본 25565)",
            290,
            65,
            CONTENT_WIDTH,
            24,
            0,
            0,
            font,
        );
        let server = control(
            hwnd,
            "EDIT",
            "",
            290,
            92,
            CONTENT_WIDTH,
            30,
            WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            201,
            font,
        );
        SendMessageW(server, EM_SETLIMITTEXT, 261, 0);
        const LOG_BUTTON_WIDTH: i32 = 140;
        const START_BUTTON_WIDTH: i32 = CONTENT_WIDTH - LOG_BUTTON_WIDTH - 8;
        let start = control(
            hwnd,
            "BUTTON",
            "실행",
            290,
            140,
            START_BUTTON_WIDTH,
            36,
            WS_TABSTOP,
            START,
            font,
        );
        let toggle_log = control(
            hwnd,
            "BUTTON",
            "로그 기록 OFF",
            290 + START_BUTTON_WIDTH + 8,
            140,
            LOG_BUTTON_WIDTH,
            36,
            WS_TABSTOP,
            TOGGLE_LOG,
            font,
        );
        let status = control(
            hwnd,
            "EDIT",
            "",
            290,
            LOG_TOP,
            CONTENT_WIDTH,
            LOG_HEIGHT,
            WS_BORDER
                | ES_READONLY as u32
                | ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | WS_VSCROLL,
            204,
            font,
        );
        let code = control(
            hwnd,
            "EDIT",
            "",
            290,
            LOG_BOTTOM + 8,
            CONTENT_WIDTH,
            56,
            ES_READONLY as u32 | ES_MULTILINE as u32,
            203,
            font,
        );
        let uptime_label = control(
            hwnd,
            "STATIC",
            "",
            290,
            LOG_BOTTOM + 66,
            CONTENT_WIDTH,
            24,
            0,
            0,
            font,
        );
        let login_status = control(
            hwnd,
            "EDIT",
            "",
            290,
            LOG_BOTTOM + 96,
            CONTENT_WIDTH,
            72,
            ES_READONLY as u32 | ES_MULTILINE as u32 | WS_VSCROLL,
            205,
            font,
        );
        let entries: Vec<Entry> = match store().and_then(|s| s.list().map_err(|e| e.to_string())) {
            Ok(list) => {
                let mut entries: Vec<_> = list.iter().cloned().map(Entry::restore).collect();
                match store()
                    .and_then(|s| Ok((CopyProfile::load(s.root())?, hidden_accounts(s.root())?)))
                {
                    Ok((copies, hidden)) => {
                        entries.retain(|e| !hidden.contains(&e.stored.id));
                        for copy in copies {
                            if let Some(account) = list.iter().find(|a| a.id == copy.account) {
                                entries
                                    .push(Entry::restore_profile(account.clone(), Some(copy.id)));
                            }
                        }
                    }
                    Err(e) => set(login_status, &format!("복사 계정 목록 오류: {e}")),
                }
                entries
            }
            Err(e) => {
                set(login_status, &format!("계정 목록 오류: {e}"));
                Vec::new()
            }
        };
        let saved_order: Vec<uuid::Uuid> =
            match store().and_then(
                |s| match std::fs::read(s.root().join("account-order.json")) {
                    Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                    Err(e) => Err(e.to_string()),
                },
            ) {
                Ok(order) => order,
                Err(error) => {
                    set(login_status, &format!("계정 순서 불러오기 오류: {error}"));
                    Vec::new()
                }
            };
        let order = restore_order(&entries, &saved_order);
        let uptime_path = match store() {
            Ok(store) => store.root().join("server-uptime.json"),
            Err(error) => {
                MessageBoxW(
                    hwnd,
                    wide(&error).as_ptr(),
                    wide("접속시간 저장소 오류").as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
                DestroyWindow(hwnd);
                DeleteObject(font);
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        let mut ui = Box::new(Ui {
            uptime: std::sync::Arc::new(std::sync::Mutex::new(uptime::Tracker::load(uptime_path))),
            uptime_label,
            last_checkpoint: std::time::Instant::now(),
            order,
            drag: None,
            server,
            login,
            copy,
            delete,
            start,
            toggle_log,
            start_all,
            account_label,
            server_label,
            status,
            code,
            list,
            login_status,
            font,
            rx,
            notify: Notify {
                tx,
                hwnd: hwnd as usize,
            },
            entries,
            server_logs: Vec::new(),
            selected: None,
            login_job: None,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *ui as *mut Ui) as isize);
        SetTimer(hwnd, 2, 1000, None);
        for &i in &ui.order {
            let e = &ui.entries[i];
            SendMessageW(
                list,
                LB_ADDSTRING,
                0,
                wide(&e.stored.name).as_ptr() as isize,
            );
        }
        ui.select(ui.order.first().copied().unwrap_or(usize::MAX));
        ShowWindow(hwnd, SW_SHOW);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                GetKeyState, VK_CONTROL, VK_MENU,
            };
            if msg.message == WM_KEYDOWN
                && [ui.server, ui.status, ui.code, ui.login_status].contains(&msg.hwnd)
                && GetKeyState(VK_CONTROL as i32) < 0
                && GetKeyState(VK_MENU as i32) >= 0
            {
                // Handle before dialog navigation and suppress the translated control character.
                match msg.wParam {
                    0x41 => {
                        SendMessageW(msg.hwnd, EM_SETSEL, 0, -1);
                    }
                    0x43 => {
                        SendMessageW(msg.hwnd, WM_COPY, 0, 0);
                    }
                    0x56 => {
                        SendMessageW(msg.hwnd, WM_PASTE, 0, 0);
                    }
                    _ => {
                        if IsDialogMessageW(hwnd, &msg) == 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        continue;
                    }
                }
                continue;
            }
            if msg.message == WM_KEYDOWN
                && msg.wParam == windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE as usize
                && ui.drag.is_some()
            {
                SendMessageW(ui.list, WM_CANCELMODE, 0, 0);
                continue;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        ui.stop_all();
        if let Some(job) = ui.login_job.take() {
            job.finish();
        }
        for e in &mut ui.entries {
            if let Some(job) = e.job.take() {
                job.finish();
            }
        }
        DeleteObject(ui.font);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn list_drag_activates_only_after_half_a_second() {
        let pressed = std::time::Instant::now();
        let mut drag = ListDrag {
            entry: 0,
            pressed,
            active: false,
            original: vec![0, 1],
        };
        assert!(!drag.activate(pressed + std::time::Duration::from_millis(499)));
        assert!(drag.activate(pressed + std::time::Duration::from_millis(500)));
    }
    #[test]
    fn reorder_keeps_worker_indices_and_restores_copy_order() {
        let mut first = entry("first");
        first.job = Some(spawn_job(async || std::future::pending().await, |_| {}));
        let mut copy = Entry::new(first.stored.clone());
        copy.profile = Some(uuid::Uuid::new_v4());
        let mut deleted = entry("deleted");
        deleted.deleted = true;
        let mut entries = vec![first, copy, deleted, entry("new")];
        let mut order = restore_order(&entries, &[]);
        assert_eq!(order, vec![0, 1, 3]);
        move_entry(&mut order, 0, 2);
        assert_eq!(order, vec![1, 3, 0]);
        assert!(entries[0].job.is_some());
        assert!(entries[1].job.is_none());
        move_entry(&mut order, 0, 0);
        assert_eq!(order, vec![0, 1, 3]);
        let saved = vec![
            entries[1].profile.unwrap(),
            uuid::Uuid::new_v4(),
            entries[0].stored.id,
        ];
        assert_eq!(restore_order(&entries, &saved), vec![1, 0, 3]);
        let root = std::env::temp_dir().join(format!("afk-order-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("account-order.json");
        save_json(&path, &saved).unwrap();
        let restored: Vec<uuid::Uuid> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(restore_order(&entries, &restored), vec![1, 0, 3]);
        entries[0].job.take().unwrap().finish();
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn deleting_original_preserves_copies_and_deleting_copy_preserves_siblings() {
        let root = std::env::temp_dir().join(format!("afk-delete-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let account = uuid::Uuid::new_v4();
        let first = CopyProfile {
            id: uuid::Uuid::new_v4(),
            account,
        };
        let second = CopyProfile {
            id: uuid::Uuid::new_v4(),
            account,
        };
        CopyProfile::save(&root, &[first.clone(), second.clone()]).unwrap();
        CopyProfile::remove_entry(&root, account, None, true).unwrap();
        assert_eq!(hidden_accounts(&root).unwrap(), vec![account]);
        assert_eq!(CopyProfile::load(&root).unwrap().len(), 2);
        CopyProfile::remove_entry(&root, account, Some(first.id), true).unwrap();
        let remaining = CopyProfile::load(&root).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);
        CopyProfile::remove_entry(&root, account, Some(second.id), false).unwrap();
        assert!(CopyProfile::load(&root).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn copies_keep_identity_but_restore_independent_servers() {
        let original = entry("original");
        let id = uuid::Uuid::new_v4();
        let mut copy = Entry::new(original.stored.clone());
        copy.profile = Some(id);
        assert_eq!(copy.stored.alias, original.stored.alias);
        assert_eq!(copy.stored.id, original.stored.id);
        assert_ne!(copy.server_path().unwrap(), original.server_path().unwrap());
        assert!(copy.server.is_empty());
        assert!(copy.job.is_none());
        let root = std::env::temp_dir().join(format!("afk-copies-{id}"));
        std::fs::create_dir_all(&root).unwrap();
        let profiles = vec![CopyProfile {
            id,
            account: original.stored.id,
        }];
        std::fs::write(
            root.join("copies.json"),
            serde_json::to_vec(&profiles).unwrap(),
        )
        .unwrap();
        let restored = CopyProfile::load(&root).unwrap();
        assert_eq!(restored[0].id, id);
        assert_eq!(restored[0].account, original.stored.id);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn duplicate_block_covers_starting_reconnecting_and_stopping_jobs() {
        let mut original = entry("original");
        original.server = "PLAY.example.net.".into();
        original.job = Some(spawn_job(async || std::future::pending().await, |_| {}));
        let copy = Entry::new(original.stored.clone());
        let other = entry("other");
        let mut entries = vec![original, copy, other];
        for state in [State::Starting, State::Active, State::Stopping] {
            entries[0].state = state;
            assert!(duplicate_target(&entries, 1, "play.example.net:25565"));
            assert!(!duplicate_target(&entries, 1, "play.example.net:25566"));
            assert!(!duplicate_target(&entries, 1, "other.example.net:25565"));
            assert!(!duplicate_target(&entries, 2, "play.example.net:25565"));
        }
        entries[0].job.take().unwrap().finish();
        assert!(!duplicate_target(&entries, 1, "play.example.net:25565"));
        assert_eq!(
            server_key("[0:0:0:0:0:0:0:1]:25565"),
            server_key("[::1]:25565")
        );
    }
    #[test]
    fn resolved_server_reservation_is_exclusive_and_released_on_drop() {
        let account = uuid::Uuid::new_v4();
        let socket = "127.0.0.1:25565".parse().unwrap();
        let reservation = ConnectionReservation::acquire(account, socket).unwrap();
        assert!(ConnectionReservation::acquire(account, socket).is_err());
        assert!(ConnectionReservation::acquire(uuid::Uuid::new_v4(), socket).is_ok());
        assert!(
            ConnectionReservation::acquire(account, "127.0.0.1:25566".parse().unwrap()).is_ok()
        );
        drop(reservation);
        assert!(ConnectionReservation::acquire(account, socket).is_ok());
    }
    #[test]
    fn batch_start_uses_each_saved_server_and_skips_running_or_unsaved_accounts() {
        let root = std::env::temp_dir().join(format!("afk-batch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut first = entry("first");
        let mut second = entry("second");
        for (name, host, port) in [
            ("first", "one.example.net", "25565"),
            ("second", "two.example.net", "25566"),
        ] {
            SavedServer {
                host: host.into(),
                port: port.into(),
            }
            .save(&root.join(name))
            .unwrap();
        }
        first.server = "unsaved-edit.example.net:12345".into();
        assert_eq!(
            first
                .prepare_saved_start(&root.join("first"))
                .unwrap()
                .as_deref(),
            Some("one.example.net:25565")
        );
        assert_eq!(
            second
                .prepare_saved_start(&root.join("second"))
                .unwrap()
                .as_deref(),
            Some("two.example.net:25566")
        );
        let mut missing = entry("missing");
        assert!(
            missing
                .prepare_saved_start(&root.join("missing"))
                .unwrap()
                .is_none()
        );
        first.job = Some(spawn_job(async || std::future::pending().await, |_| {}));
        first.state = State::Active;
        // A repeat bulk click neither changes its server nor cancels its job.
        assert!(
            first
                .prepare_saved_start(&root.join("second"))
                .unwrap()
                .is_none()
        );
        assert_eq!(first.server, "one.example.net:25565");
        assert_eq!(first.state, State::Active);
        assert!(!first.job.as_ref().unwrap().worker.is_finished());
        first.job.take().unwrap().finish();
        std::fs::write(root.join("broken"), b"invalid json").unwrap();
        assert!(second.prepare_saved_start(&root.join("broken")).is_err());
        assert_eq!(second.server, "two.example.net:25566");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn last_servers_round_trip_independently_and_replace_safely() {
        let root = std::env::temp_dir().join(format!("afk-servers-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("first.json");
        let second = root.join("second.json");
        assert_eq!(SavedServer::load(&first).unwrap(), None);
        let a = SavedServer {
            host: "play.example.net".into(),
            port: "25565".into(),
        };
        let b = SavedServer {
            host: "::1".into(),
            port: "25566".into(),
        };
        a.save(&first).unwrap();
        b.save(&second).unwrap();
        assert_eq!(SavedServer::load(&first).unwrap(), Some(a));
        assert_eq!(SavedServer::load(&second).unwrap(), Some(b));
        let replacement = SavedServer {
            host: "new.example.net".into(),
            port: "25567".into(),
        };
        replacement.save(&first).unwrap();
        assert_eq!(SavedServer::load(&first).unwrap(), Some(replacement));
        let invalid = SavedServer {
            host: "".into(),
            port: "0".into(),
        };
        assert!(invalid.save(&first).is_err());
        assert_eq!(
            SavedServer::load(&first).unwrap().unwrap().host,
            "new.example.net"
        );
        assert_eq!(SavedServer::load(&second).unwrap().unwrap().port, "25566");
        std::fs::remove_dir_all(root).unwrap();
    }
    fn entry(name: &str) -> Entry {
        Entry::new(StoredAccount {
            alias: name.into(),
            name: name.into(),
            id: uuid::Uuid::new_v4(),
            last_login: 0,
        })
    }
    #[test]
    fn connected_notification_updates_state_and_respects_stop() {
        let mut account = entry("first");
        account.update_status("로그인 성공 · 서버 설정 수신 중...".into());
        assert_eq!(account.state, State::Starting);
        account.code = "old authentication code".into();
        account.update_status(rapidbot_afk::CONNECTED_STATUS.into());
        assert_eq!(account.state, State::Active);
        assert_eq!(account.status, rapidbot_afk::CONNECTED_STATUS);
        assert!(account.code.is_empty());

        account.state = State::Stopping;
        account.status = "중지 중".into();
        account.update_status(rapidbot_afk::CONNECTED_STATUS.into());
        assert_eq!(account.state, State::Stopping);
        assert_eq!(account.status, "중지 중");
    }
    #[test]
    fn exit_archive_keeps_all_recorded_messages_and_previous_files() {
        let dir = std::env::temp_dir().join(format!("afk-logs-{}", uuid::Uuid::new_v4()));
        let mut logs = [
            ServerLog {
                account: "first".into(),
                server: "one.example.net:25565".into(),
                messages: Vec::new(),
            },
            ServerLog {
                account: "first".into(),
                server: "two.example.net:25565".into(),
                messages: Vec::new(),
            },
        ];
        save_server_logs(&dir, &logs).unwrap();
        assert!(!dir.exists());
        logs[0].messages = (0..=MAX_LOG_LINES).map(|i| i.to_string()).collect();
        save_server_logs(&dir, &logs).unwrap();
        let original = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let archived: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&original).unwrap()).unwrap();
        assert_eq!(archived.as_array().unwrap().len(), 1);
        assert_eq!(archived[0]["account"], "first");
        assert_eq!(archived[0]["server"], "one.example.net:25565");
        assert_eq!(
            archived[0]["messages"].as_array().unwrap().len(),
            MAX_LOG_LINES + 1
        );
        assert_eq!(archived[0]["messages"][0], "0");
        save_server_logs(&dir, &logs).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert!(original.is_file());
        let other = dir.join("settings.json");
        std::fs::write(&other, "{}").unwrap();
        let subdir = dir.join(format!("123-{}.json", uuid::Uuid::new_v4()));
        std::fs::create_dir(&subdir).unwrap();
        assert_eq!(clean_server_logs(&dir).unwrap(), 2);
        assert!(!original.exists());
        assert!(other.is_file());
        assert!(subdir.is_dir());
        assert_eq!(clean_server_logs(&dir).unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(clean_server_logs(&dir).unwrap(), 0);
    }
    #[test]
    fn server_logs_are_bounded_and_do_not_change_account_state() {
        let mut account = entry("first");
        account.update_status(rapidbot_afk::CONNECTED_STATUS.into());
        account.append_log("명령어 전송: /afk\nAFK enabled");
        assert_eq!(
            account.status_text(),
            format!(
                "{}\r\n1. 명령어 전송: /afk\r\n2. AFK enabled",
                rapidbot_afk::CONNECTED_STATUS
            )
        );
        assert_eq!(account.state, State::Active);
        assert!(entry("second").logs.is_empty());
        for i in 0..1_049 {
            account.append_log(&i.to_string());
        }
        let long_line = "가".repeat(1_000);
        account.append_log(&long_line);
        assert_eq!(account.logs.len(), 1_000);
        assert_eq!(account.logs.front().unwrap(), "50");
        let text = account.status_text();
        assert_eq!(text.lines().nth(1), Some("53. 50"));
        assert_eq!(text.lines().count(), 1_001);
        assert_eq!(text.lines().last().unwrap(), format!("1052. {long_line}"));
        account.state = State::Stopping;
        account.append_log("late message");
        assert_eq!(account.logs.back(), Some(&long_line));
    }
    #[test]
    fn independent_account_results() {
        let mut first = entry("first");
        let mut second = entry("second");
        first.state = State::Active;
        second.state = State::Active;
        first.done(Err("disconnected".into()));
        assert_eq!(first.state, State::Error);
        assert_eq!(second.state, State::Active);
        second.state = State::Stopping;
        second.done(Err("socket closed".into()));
        assert_eq!(second.state, State::Inactive);
        assert_eq!(first.state, State::Error);
    }
    #[test]
    fn cancelling_one_worker_keeps_other_worker_running() {
        let (tx, rx) = mpsc::channel();
        let first_tx = tx.clone();
        let mut first = spawn_job(
            async || std::future::pending().await,
            move |r| {
                first_tx.send((1, r)).unwrap();
            },
        );
        let mut second = spawn_job(
            async || std::future::pending().await,
            move |r| {
                tx.send((2, r)).unwrap();
            },
        );
        first.stop();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            (1, Ok(()))
        );
        first.finish();
        assert!(!second.worker.is_finished());
        assert!(rx.try_recv().is_err());
        second.stop();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            (2, Ok(()))
        );
        second.finish();
    }
    #[test]
    fn combined_server_address() {
        for (input, expected) in [
            (" play.example.net ", "play.example.net:25565"),
            ("play.example.net:25566", "play.example.net:25566"),
            ("127.0.0.1:1", "127.0.0.1:1"),
            ("[::1]:65535", "[::1]:65535"),
            ("[::1]", "[::1]:25565"),
            ("::1", "[::1]:25565"),
        ] {
            assert_eq!(server_target(input).unwrap(), expected);
        }
        for input in [
            "",
            ":25565",
            "localhost:",
            "localhost:0",
            "localhost:65536",
            "localhost:abc",
            "localhost:+1",
            "https://example.net",
            "bad host:25565",
            "[::1",
            "[::1]extra",
            "[localhost]:25565",
            "localhost]",
            "host:12:34",
        ] {
            assert!(server_target(input).is_err(), "{input}");
        }
        let saved = parse_server("[::1]:25566").unwrap();
        assert_eq!(saved.host, "::1");
        assert_eq!(saved.port, "25566");
    }
    #[test]
    fn server_fields() {
        assert_eq!(
            target(" play.example.net ", "25565").unwrap(),
            "play.example.net:25565"
        );
        assert_eq!(target("::1", "25566").unwrap(), "[::1]:25566");
        for (host, port) in [
            ("", "25565"),
            ("https://example.net", "25565"),
            ("example.net:123", "25565"),
            ("localhost", "0"),
            ("localhost", "65536"),
        ] {
            assert!(target(host, port).is_err());
        }
    }
}
