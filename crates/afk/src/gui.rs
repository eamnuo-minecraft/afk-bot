//! Lightweight event-driven Windows UI. Network/authentication never run on the UI thread.
#![allow(unsafe_op_in_unsafe_fn)]
use rapidbot_auth::{AccountStore, MinecraftAccount, StoredAccount};
use std::{ptr::null_mut, sync::mpsc, thread};
use windows_sys::Win32::UI::Controls::EM_SETLIMITTEXT;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::*,
    UI::{Input::KeyboardAndMouse::EnableWindow, Shell::ShellExecuteW, WindowsAndMessaging::*},
};

const LOGIN: usize = 101;
const START: usize = 102;
const START_ALL: usize = 104;
const ACCOUNTS: usize = 103;
const WAKE: u32 = WM_APP + 1;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn target(host: &str, port: &str) -> Result<String, String> {
    let host = host.trim();
    let port = port
        .trim()
        .parse::<u16>()
        .map_err(|_| "포트는 1~65535 사이의 숫자여야 합니다.")?;
    if port == 0 {
        return Err("포트는 1~65535 사이의 숫자여야 합니다.".into());
    }
    if host.is_empty() || host.contains(['/', '\\']) || host.chars().any(char::is_whitespace) {
        return Err("서버 주소에 호스트 이름 또는 IP를 입력하세요.".into());
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        bare.parse::<std::net::Ipv6Addr>()
            .map_err(|_| "포트는 별도 포트 입력란에 입력하세요.")?;
        Ok(format!("[{bare}]:{port}"))
    } else {
        Ok(format!("{host}:{port}"))
    }
}

enum Event {
    Status(usize, String),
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
    worker: thread::JoinHandle<()>,
}
impl Job {
    fn stop(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
    fn finish(mut self) {
        self.stop();
        let _ = self.worker.join();
    }
}
struct Entry {
    stored: StoredAccount,
    state: State,
    status: String,
    code: String,
    host: String,
    port: String,
    job: Option<Job>,
}
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct SavedServer {
    host: String,
    port: String,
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
    fn prepare_saved_start(&mut self, path: &std::path::Path) -> Result<Option<String>, String> {
        if self.job.is_some() {
            return Ok(None);
        }
        let Some(saved) = SavedServer::load(path)? else {
            self.status = "마지막 접속 서버가 없어 전체 실행에서 제외되었습니다.".into();
            return Ok(None);
        };
        let server = target(&saved.host, &saved.port)?;
        self.host = saved.host;
        self.port = saved.port;
        Ok(Some(server))
    }
    fn server_path(&self) -> Result<std::path::PathBuf, String> {
        Ok(store()?
            .root()
            .join(format!("server-{}.json", self.stored.id)))
    }
    fn restore(stored: StoredAccount) -> Self {
        let mut entry = Self::new(stored);
        match entry
            .server_path()
            .and_then(|path| SavedServer::load(&path))
        {
            Ok(Some(server)) => {
                entry.host = server.host;
                entry.port = server.port;
                entry.status = "마지막 접속 서버를 불러왔습니다. 실행 버튼으로 접속하세요.".into();
            }
            Ok(None) => {}
            Err(e) => entry.status = format!("서버 주소 불러오기 오류: {e}"),
        }
        entry
    }
    fn remember_server(&self) -> Result<(), String> {
        SavedServer {
            host: self.host.trim().into(),
            port: self.port.trim().into(),
        }
        .save(&self.server_path()?)
    }
    fn new(stored: StoredAccount) -> Self {
        Self {
            stored,
            state: State::Inactive,
            status: "실행할 서버를 입력하세요.".into(),
            code: String::new(),
            host: String::new(),
            port: "25565".into(),
            job: None,
        }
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
fn store() -> Result<AccountStore, String> {
    let root = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or("LOCALAPPDATA를 찾지 못했습니다.")?
        .join("RapidbotAfk/accounts");
    AccountStore::open(root).map_err(|e| e.to_string())
}
async fn authenticate(
    alias: &str,
    index: Option<usize>,
    notify: &Notify,
) -> Result<MinecraftAccount, String> {
    let store = store()?;
    let mut auth = store.authenticator(alias).map_err(|e| e.to_string())?;
    if let Ok(id) = std::env::var("RAPIDBOT_CLIENT_ID") {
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
fn spawn_job(
    f: impl AsyncFnOnce() -> Result<(), String> + Send + 'static,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Job {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker = thread::spawn(move || {
        let result = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt.block_on(async {
                tokio::select! { biased; _ = rx => Ok(()), result = f() => result }
            }),
            Err(e) => Err(e.to_string()),
        };
        done(result);
    });
    Job {
        cancel: Some(tx),
        worker,
    }
}
struct Ui {
    host: HWND,
    port: HWND,
    login: HWND,
    start: HWND,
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
    selected: Option<usize>,
    login_job: Option<Job>,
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
    hwnd
}

impl Ui {
    unsafe fn refresh(&self) {
        ShowWindow(
            self.start_all,
            if self.entries.is_empty() {
                SW_HIDE
            } else {
                SW_SHOW
            },
        );
        EnableWindow(
            self.start_all,
            i32::from(self.entries.iter().any(|e| e.job.is_none())),
        );
        let entry = self.selected.and_then(|i| self.entries.get(i));
        for control in [self.host, self.port, self.start, self.server_label] {
            ShowWindow(control, if entry.is_some() { SW_SHOW } else { SW_HIDE });
        }
        if let Some(e) = entry {
            set(
                self.account_label,
                &format!("{} · {}", e.stored.name, e.state.label()),
            );
            set(self.status, &e.status);
            set(self.code, &e.code);
            set(self.start, if e.job.is_some() { "중지" } else { "실행" });
            EnableWindow(self.start, i32::from(e.state != State::Stopping));
            EnableWindow(self.host, i32::from(e.job.is_none()));
            EnableWindow(self.port, i32::from(e.job.is_none()));
        } else {
            set(self.account_label, "계정 추가 버튼으로 시작하세요.");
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
            self.entries[i].host = text(self.host);
            self.entries[i].port = text(self.port);
        }
        self.selected = (index < self.entries.len()).then_some(index);
        if let Some(i) = self.selected {
            set(self.host, &self.entries[i].host);
            set(self.port, &self.entries[i].port);
            SendMessageW(self.list, LB_SETCURSEL, i, 0);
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
        let server = match target(&text(self.host), &text(self.port)) {
            Ok(s) => s,
            Err(error) => {
                e.state = State::Error;
                e.status = error;
                self.refresh();
                return;
            }
        };
        e.host = text(self.host);
        e.port = text(self.port);
        self.launch(i, server);
        self.refresh();
    }
    unsafe fn start_all(&mut self) {
        let mut started = 0;
        let mut skipped = 0;
        let mut errors = 0;
        for i in 0..self.entries.len() {
            let e = &mut self.entries[i];
            if e.job.is_some() {
                skipped += 1;
                continue;
            }
            let result = e
                .server_path()
                .and_then(|path| e.prepare_saved_start(&path));
            match result {
                Ok(Some(server)) => {
                    self.launch(i, server);
                    started += 1;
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
                set(self.host, &self.entries[i].host);
                set(self.port, &self.entries[i].port);
            }
        }
        if self.login_job.is_none() {
            set(
                self.login_status,
                &format!("전체 실행: {started}개 접속 시작 · {skipped}개 제외 · {errors}개 오류"),
            );
        }
        self.refresh();
    }
    fn launch(&mut self, i: usize, server: String) {
        let e = &mut self.entries[i];
        if e.job.is_some() {
            return;
        }
        e.state = State::Starting;
        e.status = "저장된 계정으로 인증 중...".into();
        e.code.clear();
        let alias = e.stored.alias.clone();
        let expected = e.stored.id;
        let notify = self.notify.clone();
        let done = notify.clone();
        e.job = Some(spawn_job(
            async move || {
                let account = authenticate(&alias, Some(i), &notify).await?;
                if account.id != expected {
                    return Err("선택한 계정과 로그인한 계정이 다릅니다. 선택한 계정으로 다시 로그인하세요.".into());
                }
                let account = rapidbot_afk::Account::Online(account);
                rapidbot_afk::run_with_status(&server, &account, false, |s| {
                    notify.send(Event::Status(i, s.into()))
                })
                .await
                .map_err(|e| e.to_string())
            },
            move |r| done.send(Event::Done(i, r)),
        ));
    }
    unsafe fn events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Status(i, s) => {
                    let e = &mut self.entries[i];
                    if s == "접속 완료 · AFK 실행 중" {
                        if let Err(error) = e.remember_server() {
                            set(
                                self.login_status,
                                &format!("{}: 서버 주소 저장 오류: {error}", e.stored.name),
                            );
                        }
                    }
                    if e.state != State::Stopping {
                        e.state = if s == "접속 완료 · AFK 실행 중" {
                            State::Active
                        } else {
                            State::Starting
                        };
                        e.status = s;
                        e.code.clear();
                    }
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
                    if let Some(i) = self.entries.iter().position(|e| e.stored.id == account.id) {
                        set(self.login_status, "이미 등록된 계정입니다.");
                        self.select(i);
                        let _ = store().and_then(|s| s.remove(&alias).map_err(|e| e.to_string()));
                    } else {
                        match store().and_then(|s| {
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
                        set(self.login_status, "계정 추가를 취소했습니다.");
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
        let Some(e) = self.entries.get(draw.itemID as usize) else {
            return;
        };
        let selected = draw.itemState & windows_sys::Win32::UI::Controls::ODS_SELECTED != 0;
        let bg = GetSysColorBrush(if selected {
            COLOR_HIGHLIGHT
        } else {
            COLOR_WINDOW
        });
        FillRect(draw.hDC, &draw.rcItem, bg);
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
        SetTextColor(
            draw.hDC,
            GetSysColor(if selected {
                COLOR_HIGHLIGHTTEXT
            } else {
                COLOR_WINDOWTEXT
            }),
        );
        let old_font = SelectObject(draw.hDC, self.font);
        let mut rect = RECT {
            left: r.left + 38,
            top: r.top,
            right: r.right - 6,
            bottom: r.bottom,
        };
        let label = wide(&format!("{} · {}", e.stored.name, e.state.label()));
        DrawTextW(
            draw.hDC,
            label.as_ptr(),
            -1,
            &mut rect,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(draw.hDC, old_font);
        if draw.itemState & windows_sys::Win32::UI::Controls::ODS_FOCUS != 0 {
            DrawFocusRect(draw.hDC, &draw.rcItem);
        }
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
    if !ptr.is_null() {
        let ui = &mut *ptr;
        match msg {
            WM_COMMAND => {
                match w & 0xffff {
                    LOGIN => ui.login(),
                    START => ui.start(),
                    START_ALL => ui.start_all(),
                    ACCOUNTS if (w >> 16) as u32 == LBN_SELCHANGE => {
                        let i = SendMessageW(ui.list, LB_GETCURSEL, 0, 0);
                        if i >= 0 {
                            ui.select(i as usize);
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
                ui.events();
                return 0;
            }
            WM_CLOSE => {
                ui.stop_all();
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
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 480,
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
        control(
            hwnd,
            "STATIC",
            "계정 선택 / 실행 상태",
            20,
            18,
            245,
            28,
            0,
            0,
            font,
        );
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
        control(
            hwnd,
            "STATIC",
            "초록: 활성화   빨강: 에러\r\n회색: 비활성화 / 연결 준비",
            20,
            408,
            245,
            48,
            0,
            0,
            font,
        );
        let account_label = control(hwnd, "STATIC", "", 290, 18, 490, 28, 0, 0, font);
        let server_label = control(
            hwnd,
            "STATIC",
            "서버 주소                              포트",
            290,
            65,
            490,
            24,
            0,
            0,
            font,
        );
        let host = control(
            hwnd,
            "EDIT",
            "",
            290,
            92,
            350,
            30,
            WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            201,
            font,
        );
        let port = control(
            hwnd,
            "EDIT",
            "25565",
            655,
            92,
            125,
            30,
            WS_BORDER | WS_TABSTOP | ES_NUMBER as u32,
            202,
            font,
        );
        SendMessageW(host, EM_SETLIMITTEXT, 255, 0);
        SendMessageW(port, EM_SETLIMITTEXT, 5, 0);
        let start = control(
            hwnd, "BUTTON", "실행", 290, 140, 490, 36, WS_TABSTOP, START, font,
        );
        let status = control(
            hwnd,
            "EDIT",
            "",
            290,
            196,
            490,
            96,
            ES_READONLY as u32 | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL,
            204,
            font,
        );
        let code = control(
            hwnd,
            "EDIT",
            "",
            290,
            300,
            490,
            56,
            ES_READONLY as u32 | ES_MULTILINE as u32,
            203,
            font,
        );
        let login_status = control(
            hwnd,
            "EDIT",
            "",
            290,
            378,
            490,
            82,
            ES_READONLY as u32 | ES_MULTILINE as u32 | WS_VSCROLL,
            205,
            font,
        );
        let entries = match store().and_then(|s| s.list().map_err(|e| e.to_string())) {
            Ok(list) => list.into_iter().map(Entry::restore).collect(),
            Err(e) => {
                set(login_status, &format!("계정 목록 오류: {e}"));
                Vec::new()
            }
        };
        let (tx, rx) = mpsc::channel();
        let mut ui = Box::new(Ui {
            host,
            port,
            login,
            start,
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
            selected: None,
            login_job: None,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *ui as *mut Ui) as isize);
        for e in &ui.entries {
            SendMessageW(
                list,
                LB_ADDSTRING,
                0,
                wide(&e.stored.name).as_ptr() as isize,
            );
        }
        ui.select(0);
        ShowWindow(hwnd, SW_SHOW);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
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
        first.host = "unsaved-edit.example.net".into();
        first.port = "12345".into();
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
        assert_eq!(first.host, "one.example.net");
        assert_eq!(first.state, State::Active);
        assert!(!first.job.as_ref().unwrap().worker.is_finished());
        first.job.take().unwrap().finish();
        std::fs::write(root.join("broken"), b"invalid json").unwrap();
        assert!(second.prepare_saved_start(&root.join("broken")).is_err());
        assert_eq!(second.host, "two.example.net");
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
