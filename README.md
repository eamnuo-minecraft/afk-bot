# afk-bot

Minecraft Java Edition 26.3(프로토콜 777) 서버의 접속을 유지하는 Rust AFK 클라이언트입니다. Windows 계정 관리 창과 토큰 기반 명령줄 실행을 제공합니다.

## 기능

- Microsoft 로그인과 암호화된 계정 저장
- 여러 계정의 독립적인 접속·중지 및 전체 실행
- 계정별 마지막 접속 서버 저장
- 서버 접속 간격 조절과 로그인 제한에 대한 제한적인 재시도
- 게임 접속 후 연결이 끊기면 1분 간격으로 최대 60회 자동 재접속
- KeepAlive, Ping, 위치 보정, 로딩 확인, 서버 전환 등 접속 유지에 필요한 프로토콜 처리

재접속에 성공하면 실패 횟수를 초기화하며, 연속 60회 실패하면 중지합니다. 중지 버튼이나 창 닫기, 명령줄의 Ctrl+C로 종료하면 재접속하지 않습니다. 최초 접속 실패는 기존 로그인 제한 재시도만 적용됩니다.

월드·엔티티 시뮬레이션, 이동·전투·채굴 자동화, 경로 탐색, 입력 녹화는 포함하지 않습니다. 서버의 AFK 제한을 우회하지 않습니다.

## 실행

```powershell
cargo build --release
```

Windows에서는 `target/release/rapidbot-afk.exe`를 실행해 계정을 추가하고 서버에 접속합니다. 기본 Cargo 대상은 AFK 실행 파일입니다.

빌드 출력은 기본 `target/` 폴더를 사용합니다. `debug/`는 개발용, `release/`는 배포용입니다.
실행 중인 EXE는 덮어쓸 수 없으므로, 새 버전을 빌드하기 전에 프로그램을 종료하세요.

명령줄 실행, 계정 저장 위치, 지원 범위는 [AFK 사용 안내](docs/afk-build.md)를 참고하세요.

## 프로젝트 구성

| 크레이트 | 역할 |
|---|---|
| `rapidbot-afk` | AFK 세션, Windows GUI, 명령줄 실행 |
| `rapidbot-auth` | 계정 인증, 토큰 저장·갱신, 세션 인증 |
| `rapidbot-connect` | 서버 주소 해석과 접속 암호화 지원 |
| `rapidbot-protocol` | 패킷, 프레이밍, 압축, 암호화 |
| `rapidbot-buf` / `rapidbot-buf-derive` | 네트워크 데이터 인코딩·디코딩 |
| `rapidbot-nbt` | 프로토콜에서 사용하는 NBT 처리 |

인증 라이브러리의 계정 관리, Realms 및 채팅 서명 검증 API는 유지합니다. 별도 인증 CLI와 개발 예제 실행 파일은 빌드 대상에서 제거했습니다.

## 개발 및 검증

```powershell
cargo test --workspace --all-features --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo build --release -p rapidbot-afk --locked
```

실행 파일 타깃은 `rapidbot-afk` 하나입니다. 나머지 크레이트는 라이브러리이며, CI는 라이브러리와 테스트도 함께 검증합니다.

프로토콜 버전을 갱신할 때는 `tools/fetch_vanilla.py`와 `tools/gen_packet_ids.py`를 사용합니다. 생성된 패킷 ID 전체 목록은 수신 패킷 검증에도 필요합니다.

로컬 테스트는 실제 Microsoft 로그인이나 운영 서버에서의 장시간 접속을 보증하지 않습니다. 기여 방법은 [CONTRIBUTING.md](CONTRIBUTING.md)를 참고하세요.

허용된 서버에서 사용하세요. [행동 규범](CODE_OF_CONDUCT.md)과 [MIT 라이선스](LICENSE)를 따릅니다.
