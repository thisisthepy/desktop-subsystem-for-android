# PROJECT

DSA의 로드맵이다. 앞으로 할 일과 아직 정하지 않은 것만 적는다.

- 왜 이렇게 만드는지와 결정: [docs/INTENT.md](docs/INTENT.md)
- 무엇을 약속하는지(요구사항과 수용 기준): [docs/SPEC.md](docs/SPEC.md)
- 조사와 측정: [docs/RESEARCH.md](docs/RESEARCH.md)
- 이미 나온 것: [CHANGELOG.md](CHANGELOG.md)

## 이 문서를 고치는 때

1. 릴리스할 때마다 고친다. 그 릴리스로 끝난 항목은 지우고 CHANGELOG에 남긴다.
2. 소유자가 답한 질문은 지우고, 답은 INTENT와 SPEC에 결정으로 적는다.
3. 새로 미루는 일이나 새로 생긴 질문은 생긴 그 변경에서 여기에 더한다. 다른 문서에는 이 문서의 항목을 가리키기만 한다.

## 다음 릴리스 후보

순서와 묶음은 소유자가 정한다.

| 항목 | 내용 | 근거 |
|---|---|---|
| 메모리 (1.2.x) | 1.0 뒤로 미룬 줄이기 작업. 진단 1, 3, 6, 7부터 | RESEARCH R55 |
| 대기 CPU | 남은 주기 타이머를 이벤트로 바꾼다. 창 관리자의 500 ms 최소 간격은 PC 확인 뒤 | NFR-3 |
| YouTube | 1.0 뒤로 미룬 8개 문제. 6은 소유자 지시를 기다린다 | RESEARCH R58 |
| 1.2.0 | 지금 코드로 `preview`에서 준비한다. 버그 수정은 `preview`로 보낸다 | INTENT D16 |
| 1.3.0 새 구조 | 커널 프로세스와 격리 칸(`develop`). 아래 "새 구조를 만드는 순서"의 단계 0부터 | INTENT D1 |

## 새 구조를 만드는 순서 (1.3.0, `develop`)

INTENT D1의 구조(커널 프로세스와 앱별 격리 칸)를 이 순서로 만든다. 위험 1~5와 먼저 잴 것은 설계 문서(2026-12-13, RESEARCH R80~R102)의 것이다. 단계마다 "넘어가는 조건"을 채운 뒤에 다음 단계를 시작한다. 수치는 RESEARCH에 적고, 목표를 넘으면 SPEC 항목에 적는다.

### 왜 재는 것부터 하는가

가장 큰 위험은 Windows `arch/`의 메모리 관리가 진짜 커널의 기대를 정확히, 빠르게 따르느냐다. 여기서 막히면 구조 전체가 막히므로 이것부터 시험한다.

1. zygote의 fork: 격리 칸에 메모리를 붙이고 떼는 비용과 COW 정확성
2. binder의 메모리 매핑
3. 시그널, `futex`, `ptrace`
4. 커널 파일 시스템이 Windows 캐시를 쓸 때 `/data`의 쓰기와 일관성
5. 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM

이 구조에서는 앱의 시스템 콜 하나가 격리 칸을 나갔다 오는 일(exit) 한 번이 된다. 2026-12-06에 이 비용이 성패를 가른다고 봤고, 아직 재지 않았다(RESEARCH R101). 줄일 방법의 후보(모두 미확인): 커널 없이 처리할 수 있는 가벼운 호출(`clock_gettime` 같은 vDSO)은 격리 칸 안에서 끝내고, binder처럼 자주 도는 경로는 한 번의 exit에 여러 일을 묶는다. 첫 시험은 **WHP exit 왕복 시간과, FLO를 쓸 때 Android의 초당 시스템 콜 수**를 재는 것이다.

### 단계

| 순서 | 단계 | 하는 일 | 넘어가는 조건 | 근거 |
|---|---|---|---|---|
| 0 | 기준선 재기 | 세 값은 Windows `arch/`를 만들기 전에 지금 DSA에서 먼저 잴 수 있다. 쉬는 Android가 건드리는 메모리, 초당 시스템 콜 수, CTS 기준 통과율이다. 여기에 WHP exit 왕복 시간을 더한다. 지금 VM 구조의 값(앱 없음 292~422 MiB, FLO 하나 1,220 MiB, 쉬는 동안 초당 시스템 콜 113번, binder 트랜잭션 초당 약 61번)은 RESEARCH R81, R100에 있다 | 네 값이 측정 환경과 함께 RESEARCH에 있다. FLO를 쓸 때의 초당 시스템 콜 수와 WHP exit 왕복 시간으로 시스템 콜 비용을 계산해 RESEARCH에 적는다 | INTENT D1, D8, SPEC NFR-1, FR-48 |
| 1 | 정책을 core로 모으기 | 끝났다(2026-12-14 확인). ARCHITECTURE §4의 20단계 가운데 19개가 끝났고, 남은 단계 4는 VM 구조만의 일이라 `preview`의 몫이다 | 끝남 | INTENT D13, ARCHITECTURE §4 |
| 2 | 코드를 `dsx/`와 `subsystems/dsa/`로 옮기기 | 아래 "작업 계획"의 트랙 A | `dsx/`가 DSA 없이 빌드되고, `dsa/`에 VM 구조의 코드만 남는다 | INTENT D34, SPEC NFR-12, ARCHITECTURE §1 |
| 3 | 커널 `arch/` | 커널 소스에서 `arch/` 하나만 새로 만들고 나머지(VFS, binder, SELinux, 네트워크, 스케줄러, 메모리 관리)는 진짜를 그대로 쓴다. UML 방식을 따르고, 페이지 표 대신 WHP 격리 칸에 메모리를 붙이는 호출로 바꾼다. 커널은 SMP로 모든 CPU에서 동시에 돈다. | `dsa-kernel.exe`가 커널을 시작하고, 커널 프로세스가 둘 이상의 CPU에서 동시에 시스템 콜을 처리한다 | INTENT D1, D2, SPEC FR-48 |
| 4 | 격리 칸과 시스템 콜 전달 | `dsx/syscall/`을 처음부터 여기에 만든다. Android 프로세스마다 호스트 프로세스 하나와 WHP 격리 칸 하나. `syscall` 명령이 그대로 걸려 커널 프로세스로 간다. vDSO의 시간은 격리 칸 안에서 끝낸다 | 고치지 않은 x86_64 바이너리의 `syscall`이 빠짐없이 커널 프로세스에 닿고, 격리 칸 밖 메모리와 Windows API에 닿지 못한다. WHP exit 왕복 시간을 이 구현으로 다시 잰다 | INTENT D1, D12, SPEC FR-48, FR-52 |
| 5 | fork (위험 1) | 진짜 커널이 COW를 결정하고, `arch/`는 공유 메모리 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓰기가 일어난 페이지만 나눈다. zygote는 fork를 자주 하므로, 격리 칸에 메모리를 붙이고 떼는 비용이 충분히 빠른지가 핵심 질문이다 | COW 정확성 시험이 통과하고, fork 한 번의 시간과 나뉘는 페이지 수, 앱 시작 시간을 기록한다 | INTENT D1, SPEC FR-48 |
| 6 | binder와 커널 정확성 (위험 2, 3) | binder의 메모리 매핑, 시그널, `futex`, `ptrace` | binder 왕복 지연과 `mmap` 비용을 기록하고, 시그널, `futex`, `ptrace`의 동작 시험이 통과한다 | INTENT D1 |
| 7 | 파일 (위험 4) | 커널의 파일 시스템이 호스트 파일 위에서 호스트의 캐시를 쓴다. 캐시는 하나. 시스템 이미지와 `/data`의 모양은 INTENT D11에 있다 | `/data`의 쓰기 순서, `fsync`, 갑작스러운 종료 뒤 상태의 시험이 통과하고, 큰 파일을 읽어도 익명 메모리가 늘지 않는다 | INTENT D11, SPEC FR-51, NFR-9 |
| 8 | 서비스 | Android의 `init`이 서비스를 켜고 끈다. Windows 서비스는 `dsa-hostd` 하나이고 Android 프로세스는 그 잡 오브젝트 안에 있다. 프로세스 상태를 Windows 우선순위로 잇고, lazy HAL과 lazy binder 서비스를 늘린다 | 작업 관리자에 서비스와 앱마다 프로세스가 보이고, `dsa-hostd`를 끝내면 남는 프로세스가 없으며, 우선순위가 상태 바뀜 이벤트로 바뀐다 | INTENT D9, D10, SPEC FR-2, FR-44 |
| 9 | HAL과 장치 | 장치 일은 커널 프로세스가 호스트 API로 직접 한다. 가상 장치와 VM 소켓이 없다. 네트워크, 파일 공유, USB, 소리, 카메라, 위치, 동영상 코덱을 지금 구현에서 바꾼다(SPEC 각 항목의 "지금 구현과의 차이") | SPEC FR-26, FR-28, FR-29, PR-4의 수용 기준이 새 구조에서 통과하고, 장치는 앱이 열 때 열고 닫을 때 놓는다 | INTENT D5, SPEC FR-26, FR-28, FR-29, PR-4, PR-7 |
| 10 | 창과 그래픽 | 앱마다 호스트 창 하나. 합성기와 렌더러가 제어와 그래픽 스트림을 커널 프로세스와 직접 잇는다. Vulkan 원격의 전송을 커널 프로세스 안의 연결에 맞춘다 | SPEC FR-3, FR-4, PR-1, PR-3의 수용 기준이 통과하고, 창 동작을 1.0.0과 비교한 캡처가 있다 | INTENT D3, D4, D23, SPEC FR-3, PR-1, PR-3 |
| 11 | 메모리 확인 (위험 5) | 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM을 잰다. 남은 측정: 커널 프로세스의 실제 크기, 호스트가 건드리지 않은 페이지를 내보내는 속도, 앱이 떠 있을 때의 값 | 앱이 없을 때 100 MiB 미만(NFR-1). 아니면 깨어남과 건드리는 범위를 줄이는 일(INTENT D8의 방법)을 이 단계에서 한다 | INTENT D8, SPEC NFR-1, NFR-2 |
| 12 | 다른 호스트 | macOS(Hypervisor.framework 격리 칸), Linux와 Android(통과), WebAssembly(wasm 커널). Windows의 구현에서 OS 중립 부분을 core로 옮긴 뒤 부른다 | SPEC FR-49, FR-50의 수용 기준 | INTENT D1, D13, SPEC FR-49, FR-50 |

단계를 막는 질문: 단계 12는 Q17~Q20과 Q25다. 질문은 아래 "정해 주셔야 할 것"에 있다.

같은 단계 안에서도 시험 순서는 위험 1부터 5까지의 순서를 지킨다. AI 에이전트(FR-45)는 아래 트랙 B의 B11이다. 터미널(FR-46), 서명할 수 있는 배포물(NFR-11)은 단계 8 이후 어느 때든 할 수 있고, NFR-11의 규칙은 단계 3부터 모든 코드가 지킨다.

### 작업 계획: `dsx/` 코어로 나누기와 새 구조 쓰기 (2026-12-14 시작)

소유자 지시(2026-12-14): 지금의 DSA 코드를 DSX 코어(`dsx/`)와 DSA(`subsystems/dsa/`)로 나누며 리팩토링하고, 그러면서 새 구조의 코드를 쓰기 시작한다. 목표는 DSA를 완성하는 것이지만 DSA만을 위한 코드로 쓰지 않는다. 모든 코드는 DSL, DSW, DSG가 그대로 쓸 DSX 코어로 쓴다. 구현은 서브에이전트가 하고, 주 세션은 목표를 나눠 맡기고, 검토, CI, 병합, Core sync, PC 확인을 한다(2026-12-19 소유자). 구현은 Claude Docs의 설계 문서("DSA/DSX 새 구조: 커널 exe와 앱별 격리 칸")와 INTENT를 따른다. 설계는 확정된 것이고, 구현이 어긋나면 구현을 고친다.

세션이 압축된 뒤에는 이 절의 "지금 위치"부터 읽고 이어 간다.

#### 지금 위치

2026-12-20에 다시 적었다. 끝난 일의 기록은 CHANGELOG, RESEARCH, 병합된 PR에 있다.

| 작업 | 상태 |
|---|---|
| A1, A2, A3 | 끝났다(PR 1783~1852). A1의 창을 PC에서 1.0.0 캡처와 비교하는 일만 B8 뒤에 남았다 |
| B1, B2 | 코드가 들어갔다(PR 1784, 1796, 1816). 실제 RAM은 B9에서 잰다 |
| B3, B7 | 코드가 들어갔다(PR 1812). 커널 경로의 부팅과 VM 사용자의 `/data` 옮기기가 이 모양을 쓰게 하는 일은 B8에 있다 |
| B4, B5, B6 | 끝났다(B4: PR 1772~1799, 1869, 1871. B5: PR 1815, 1821. B6: PR 1811, 1875) |
| B8 | 진행 중(에이전트). 디스크 복사와 커널 경로 부팅(PR 1877, 1879)과 모든 프로세서 묶음(PR 1887)이 들어갔다. 실행 파일 이름, 설치, 공유 폴더, 이미지와 부팅 시험, `/data` 옮기기, 로그 읽기, 공유 메모리 연결, VM 경로 삭제가 PR 1880~1890에 열려 있다 |
| B9, B11 | B8 뒤 |
| B10 | Linux 호스트의 커널 프로세스, 게스트 프로세스, 컨테이너, 장치, 네트워크가 들어갔다(PR 1836~1876). macOS는 격리 칸과 arm64 커널까지 들어갔고(PR 1835, 1854), 커널은 4 KiB 쪽 그대로 돌고 커널 안 매핑만 16 KiB 단위로 맞춘다(2026-12-20 소유자 결정, R144). WebAssembly는 시작하지 않았다 |

작업 하나가 병합될 때마다 그 PR이 이 표를 고친다.

#### 2026-12-14에 확인한 출발점

- 정책을 core로 모으는 20단계(ARCHITECTURE §4)는 19개가 끝났다. 남은 단계 4(메모리 증가 실패 정책)는 VM 구조에만 있는 일이라 `preview`의 몫이다. 위 표의 단계 1은 끝난 것으로 본다.
- 크기: `dsa/host/core` 25만 줄, Windows 18만 줄, 게스트 17만 줄, 프로토콜 13만 줄, Linux 9만 줄, macOS 6만 줄, 그래픽 6만 줄. CI와 스크립트 80개 파일이 `dsa/` 경로를 쓴다.
- core는 crate 하나이고 층 사이가 서로 물려 있다. 공용 모듈(`host_api`, `settings`, `update`, `org_policy`, `ui_text`)이 안드로이드 모듈을 149번, 창 모듈을 111번 부른다. `session.rs`(9,736줄)는 안드로이드 모듈 15개를 부른다. 층마다 crate로 나누려면 이 방향을 먼저 뒤집어야 한다.
- 다른 층에 거의 기대지 않는 것은 files, process, memory다. 이것부터 뗀다.
- Windows 어댑터 18만 줄 가운데 VM 구조에만 있는 것은 27개 파일 약 1만 5천 줄이다(HCS, hvsocket, VM 메모리, 디스크). 창과 합성기가 7만 줄로 가장 크다.
- Cargo는 작업 공간 밖의 폴더를 멤버로 받지 않는다(실험으로 확인). 그래서 작업 공간을 둘로 한다. `dsx/Cargo.toml`은 코어의 작업 공간이고 두 저장소에 같다. DSA의 작업 공간은 옮기는 동안 `dsa/Cargo.toml`, 끝나면 `subsystems/dsa/Cargo.toml`이며 `dsx/<층>`을 경로로 의존한다. 루트에 `Cargo.toml`을 두지 않는다.
- `window.mingw.rs` 같은 접미사 파일은 `#[cfg]`와 `#[path]`로 고를 수 있다(실험으로 확인).
- DSX 저장소에는 아직 코드가 없다. `dsx/`의 첫 코드는 여기서 만들고 Core sync가 가져간다.

#### 큰 그림: `dsx/`의 모양

| 패키지 | 폴더 | 담는 것 | 기대는 것 |
|---|---|---|---|
| `dsx-base` | `dsx/base/` | 어느 층에도 속하지 않는 작은 도구(`hex`, `percent`, `png`, `queue`, `color`, 로그 파일, 추적) | 없음 |
| `dsx-protocol` | `dsx/protocol/` | 프로토콜 정의, 생성기, 전송, 벡터 | base |
| `dsx-files` | `dsx/files/` | 경로 규칙, 파일 공유, 볼륨 값, 호스트 파일 캐시 | base |
| `dsx-memory` | `dsx/memory/` | 메모리 정책과 기록, 공유 메모리 규칙, 새 구조의 주소 공간(호스트 메모리를 격리 칸에 붙이기, COW) | base |
| `dsx-syscall` | `dsx/syscall/` | 격리 칸(WHP, Hypervisor.framework)과 시스템 콜 전달. 새로 쓴다 | base, memory |
| `dsx-process` | `dsx/process/` | 게스트 프로세스마다의 호스트 프로세스, 수명, 우선순위, 세션 상태 기계, 전원 정책 | base, memory, syscall |
| `dsx-hal` | `dsx/hal/` | 장치 정책과 어댑터, GPU 고르기, Vulkan 원격의 호스트 쪽 | base, protocol, files, memory |
| `dsx-window` | `dsx/window/` | 합성기, 캡션, 입력, IME, 접근성 | base, protocol, hal |
| `dsx-api` | `dsx/api/` | 로컬 API 틀, 설정 저장소, 업데이트 | 위 전부 |

- 화살표는 한 방향이다. 아래 줄의 패키지는 윗줄만 부른다. Cargo가 순환을 거절하므로 이 방향은 빌드가 지킨다.
- 패키지 안에서 모든 호스트에 공통인 코드는 접미사 없는 파일, 한 호스트의 코드는 `.mingw.rs`, `.macos.rs`, `.linux.rs`다. 지금의 플랫폼 crate 셋은 이 접미사 파일이 되어 없어진다.
- 게스트가 무엇인지(안드로이드, Linux 배포판, Windows, macOS)는 `dsx/`가 모른다. 게스트마다 다른 것은 trait이나 데이터로 받는다. 안드로이드의 것(APK, adb, Play, 번역, verified boot, 루트 승인, 이미지)은 `subsystems/dsa/`가 그 trait을 채운다. DSL, DSW, DSG도 같은 자리를 채운다.
- VM 구조에만 있는 코드는 `dsx/`로 가지 않는다. `develop`이 PC에서 계속 돌아야 창과 장치를 확인할 수 있으므로, 커널 프로세스가 같은 일을 맡을 때(B8)까지 `dsa/`에 두고 그때 지운다. `dsa/` 폴더는 그때 없어진다.

#### 트랙 A: 있는 코드를 옮기기

모든 작업에 공통인 규칙이다.

1. 옮기는 PR은 옮기기만 한다. 파일은 `git mv`로 옮겨 이력을 잇고, 동작을 고치는 줄을 섞지 않는다. 경계를 뒤집는 PR은 옮기지 않는다.
2. 옮긴 코드의 시험이 같이 옮겨 가고, 옮기기 전과 같은 값으로 통과한다.
3. PR마다 트리가 빌드된다. `dsx/`를 건드린 PR이 병합되면 Core sync를 돌려 DSX로 보낸다.

| 작업 | 하는 일 | 끝난 조건 |
|---|---|---|
| A1 창 | 공용 창 관리자를 `dsx/window/`로 옮긴다: `TaskWindows`와 `WindowHosts`의 별칭(`AppInfo`에 묶임), `gpu_reset`, `frame_stall`, `program_exit`, `window_monitor`의 감싼 함수, `tasks`, `app_windows`, `background::MediaCommand`를 게스트 이름 없이. 남은 플랫폼 창 코드(합성기 기록, 트레이, 위젯 창, 키 맵 따라가기)는 안드로이드 타입(설정, 상태, 작업 목록, 위젯 목록)을 값이나 trait으로 받게 바꾼 뒤 옮긴다. 창 동작 규칙(AGENTS "Window behaviour changes")대로 에이전트 하나만 | SPEC FR-3, FR-4의 수용 기준과 PC 캡처를 1.0.0과 비교 |
| A2 api | `host_api`와 `settings`의 남은 부분을 `dsx/api/`로. 진입점(`dsa-hostd`, `dsa-wm`, `dsa-gfx`, 앱 창 exe)은 `subsystems/dsa/`가 조립한다. `follower::follow_status`도 여기서 옮긴다 | `dsx/`가 DSA 없이 빌드되고 시험이 통과한다 |
| A3 `subsystems/dsa/` | 안드로이드 모듈, 게스트(`dsa/guest/`), CLI, 설치 프로그램과 셸 통합, 설정 앱, 이미지 구성을 옮긴다. 바깥 앱은 `apps/`, gfxstream 패치는 `patches/gfxstream/`(업스트림 PR 문안이 든 `README.md`와 함께), `dsa/graphics/`의 호스트 쪽은 `dsx/hal/`로. A1, A2 뒤 | `dsa/`에 VM 구조의 코드만 남는다 |

#### 트랙 B: 새 구조의 코드

새 파일만 만들므로 트랙 A와 파일이 겹치지 않는다. 위 "단계" 표의 3~12를 작업으로 푼 것이다.

| 작업 | 하는 일 | 끝난 조건 | 단계 |
|---|---|---|---|
| B1 커널 메모리를 설계대로 | 설계: 커널 자료(slab, 페이지 표 등)는 커널 exe의 메모리이고, 쓰지 않는 부분은 Windows가 줄인다. 고정 메모리, 핫애드, 부팅 예약이 없다. 지금 구현은 커널이 풀을 물리 램처럼 쥐고 1 GiB로 시작해 128 MiB씩 더 받으며, 그만큼 쪽 목록을 둔다(RESEARCH R136, R137). 이것을 설계대로 바꾼다 | 커널이 쓰지 않는 램을 쥐지 않고, 쪽 목록과 받은 크기가 쓰는 양을 따라 줄어든다. 커널 시험 통과 | 3, 11 |
| B2 앱 메모리를 설계대로 | 설계: 앱 메모리는 그 호스트 프로세스의 일반 메모리이고, 여럿이 함께 쓰는 쪽(zygote의 공유, 공유 메모리, 파일 매핑)만 공유 구역에 둔다. 지금은 앱이 새로 얻은 쪽만 앱 프로세스에 있고(PR 1700, R127), 복사로 생긴 쪽과 커널이 만진 쪽은 풀에 남는다. 앱만 쓰는 쪽은 앱 프로세스의 개인 메모리에 둔다(2026-12-15 소유자, INTENT D8) | 앱 하나만 쓰는 쪽이 모두 그 앱 프로세스의 개인 메모리에 있고 작업 관리자에 앱의 몫으로 보인다 | 5, 11 |
| B3 `/data`의 캐시 하나 | 시스템 파일은 이미 설계대로다: 호스트 파일을 읽기 전용 디스크로 보이고 EROFS가 DAX로 호스트 캐시의 쪽을 그대로 쓴다(PR 1716). 쉴 때 커널 프로세스에 보이는 `system.img`의 쪽(2026-12-19에 906 MiB)은 이 한 벌이다. 남은 것은 `/data`다. 모양은 INTENT D11에 정해졌다: 이름과 속성은 ext4에, 내용은 번호로 된 호스트 파일에 fscrypt로 암호화된 채 둔다. 호스트 캐시를 거치지 않고 읽고(`FILE_FLAG_NO_BUFFERING`), 푼 내용은 그 파일을 쓰는 앱 프로세스의 메모리에 한 벌만 둔다 | SPEC FR-51의 수용 기준: `/data`의 큰 파일을 읽은 뒤 호스트 캐시에도 커널 프로세스에도 그 내용이 없고, 푼 내용은 그 앱 프로세스에만 있다 | 7 |
| B4 네트워크의 남은 일 | 연결 정보의 남은 질문(`RTM_GETLINK`, `/sys/class/net`, IPv4만 묻는 `RTM_GETADDR`. R140), VPN(실제 VPN 앱으로 확인, 호스트의 UDP 소켓을 `sock_diag`에 보이기, `unreachable` 규칙을 "길 없음"과 구분), 프록시 407 인증(사용자 권한 프로세스가 SSPI 토큰을 만든다), `ping`(지금 `Network is unreachable`) | SPEC FR-28의 수용 기준 | 9 |
| B5 호스트와 게스트 사이 | 호스트 프로그램이 다시 시작했을 때 게스트에 알리기, `\\dsx`(Windows는 WinFsp, SPEC FR-29) | 각 SPEC 항목의 수용 기준 | 9 |
| B6 커널의 남은 일 | 부팅 중 코어 하나가 게스트 코드에서 나오지 않아 멈춘 일의 원인(R139), 커널 BTF, `HAVE_PERF_REGS`, `vfork`로 만든 프로세스의 `exec`, mTHP(메모리를 얼마나 더 쓰는지 재기), 하드웨어 중단점과 감시점, 추적하지 않는 프로세스의 `/proc/<pid>/syscall`, 커널 자신의 코드에 끼어드는 선점 | 커널 시험 통과, SPEC FR-48 | 3, 6 |
| B7 파일 일관성 | 호스트 캐시 위 `/data`의 쓰기 순서, `fsync`, 갑작스러운 종료(위험 4) | `/data` 일관성 시험 | 7 |
| B8 서비스, 장치, 창 | `dsa-hostd`가 커널 프로세스와 Android 프로세스를 잡 오브젝트 안에서 시작한다. HAL이 `dsx/hal/`을 직접 부르고, 합성기와 렌더러가 커널 프로세스와 직접 이어진다. 여기서 VM 구조의 코드를 지운다. A3 뒤 | SPEC FR-3, FR-4, FR-26, FR-28, FR-29, PR-1, PR-3, PR-4의 수용 기준이 VM 없이 통과한다 | 8, 9, 10 |
| B9 메모리 확인 | 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM(위험 5). Intel 드라이버가 렌더러 안에 푸는 셰이더 캐시(R138)도 여기서. B1~B3 뒤 | 앱이 없을 때 100 MiB 미만(NFR-1) | 11 |
| B10 다른 호스트 | macOS(`compartment.macos.rs`, Hypervisor.framework), Linux와 Android(통과), WebAssembly. 호스트 시계가 바뀐 알림(Linux `TFD_TIMER_CANCEL_ON_SET`, macOS `NSSystemClockDidChangeNotification`)도 그 호스트와 함께 | SPEC FR-49, FR-50 | 12 |
| B11 AI 에이전트 | 앱 하나의 스크린샷(그 태스크의 버퍼만 읽는다. 가려진 창도 찍고, `FLAG_SECURE` 창은 검은 화면), 트리 읽기(같은 노드는 같은 id, 두 좌표계와 배율), 입력(끌기, 밀기, 여러 손가락, 마우스 이동, 휠, 오른쪽 클릭, 텍스트), 이것들을 로컬 API와 `dsa` 명령(`--json`)으로, MCP 서버, 안전(앱별 허락, 에이전트 입력의 표시와 기록, 소유자가 멈추기). 규칙은 `dsx/`에 두고 UIA(macOS는 AX) 연결만 플랫폼마다. A1, A2 뒤 | SPEC FR-45의 수용 기준 | 없음 |

게스트가 보는 것은 호스트 자체다(FR-54): 장치는 B8에서 맞춘다. B8은 A3이 끝나 있어야 한다.

#### 속도를 올리는 방법

1. **두 트랙을 번갈아 한다.** A는 있는 파일을, B는 새 파일을 다루므로 겹치지 않는다. 한쪽이 CI나 PC 확인을 기다리는 동안 다른 쪽을 한다.
2. **옮기기는 스크립트로 한다.** 옮길 파일과 바뀔 경로를 표 하나로 적고, 그 표를 읽는 스크립트가 `git mv`와 `use` 경로, `Cargo.toml`, CI 경로를 한 번에 바꾼다. 손으로 파일을 하나씩 옮기지 않는다.
3. **컴파일 확인은 건드린 패키지만, 시험은 묶어서 한다.** PR마다 `scripts/compile-check.ps1`로 건드린 패키지만 확인하고 바로 병합한다("Branches" 10). 전체 시험은 PR 몇 개가 쌓였을 때 `develop`에서 Checks를 한 번 돌리고, 깨진 것을 그 자리에서 고친다.
4. **패키지를 쪼개면 다시 빌드할 것이 줄어든다.** 25만 줄짜리 crate 하나는 한 줄을 고쳐도 통째로 다시 빌드한다. A0부터 패키지가 나뉘는 만큼 확인이 빨라진다.
5. **구현은 서브에이전트가 나눠 한다.** 에이전트마다 고치는 파일이 겹치지 않게 맡기고, 다른 에이전트의 파일이 필요하면 주 세션에 넘긴다. 에이전트는 빌드와 시험을 하지 않고(AGENTS "Background agents"), CI와 병합과 PC 확인은 주 세션이 한다.
6. **설계에서 어긋난 것부터 고친다.** B1과 B2는 설계와 다른 구현을 바로잡는 일이라 다른 일보다 먼저 한다.

### 먼저 잴 것과 남은 측정

| 측정 | 무엇을 | 단계 | 근거 |
|---|---|---|---|
| 지금 DSA의 기준값 | 새 구조를 만들기 전에 VM 구조에서 앱 없이 쉴 때, FLO를 연 때, Play 서비스가 깨어날 때의 실제 RAM(private와 PSS, 익명과 파일), 쉬는 Android가 건드리는 메모리 | 0 | INTENT D1, D8, SPEC NFR-1 |
| 시스템 콜 비용 | WHP exit 한 번의 왕복 시간, FLO를 쓸 때의 초당 시스템 콜 수, binder `mmap`의 비용 | 0, 4, 6 | INTENT D1, RESEARCH R101 |
| `getuid`와 `gettid` | 새 구조에서 Android와 실제 앱(FLO)을 띄워, 두 호출을 어느 프로세스와 코드가 초당 몇 번 부르는지와 CPU 몫을 잰다. 지금 값은 Android 전체의 합계뿐이다(`getuid` 초당 1,377번, `gettid` 1,134번, 계산으로 CPU 한 개의 약 1.3%). 잰 값을 소유자에게 보고하고, 격리 칸 안에서 바로 답할지 그때 다시 정한다(소유자, 2026-12-16). 바로 답하면 FR-48의 수용 기준에 예외가 생기고, 추적과 seccomp 필터가 있을 때 커널로 보내는 길이 필요하다 | 11 | RESEARCH R103, R129, SPEC FR-48 |
| 호환성 | CTS 기준 통과율을 VM 구조와 견준다 | 0, 4 | INTENT D1, SPEC FR-48 |
| zygote fork | fork 한 번의 시간과 COW로 나뉘는 페이지 수, 앱 시작 시간 | 5 | INTENT D1 |
| 커널 정확성 | 시그널, `futex`, `ptrace`의 동작 | 6 | INTENT D1 |
| 파일 일관성 | 호스트 캐시 위 `/data`의 쓰기 순서, `fsync`, 갑작스러운 종료 뒤 상태 | 7 | INTENT D11 |
| 백그라운드 깨어남 | 쉬는 동안 깨어나는 프로세스와 횟수, 그 CPU와 메모리 비용 | 8, 11 | INTENT D7, D9 |
| 쉴 때 RAM | 앱 없이 100 MiB 미만인지, FLO를 연 때의 값, 커널 프로세스의 실제 크기(지금 VM 커널은 회수 불가 slab 77, 페이지 표 28, vmalloc 41 MiB), 건드리지 않은 페이지를 내보내는 속도 | 11 | SPEC NFR-1 |

### 다시 확인할 것

설계 문서가 기억에 기대어 적어 문서로 다시 확인해야 하는 것이다.

- Win32 API에는 fork가 없지만 NT 커널에는 있다. WSL1의 `lxcore.sys`는 NT 메모리 관리자에게 주소 공간을 copy-on-write로 복제하게 해서 fork를 처리했다. 사용자 모드에서도 `RtlCloneUserProcess`, `NtCreateProcessEx`로 부를 수 있다. (단계 5 전에 확인한다.)
- Windows Terminal 프래그먼트의 경로: 모든 사용자용은 `%ProgramData%\Microsoft\Windows Terminal\Fragments\DSA`, 사용자별은 `%LOCALAPPDATA%\Microsoft\Windows Terminal\Fragments\DSA`. (FR-46을 만들기 전에 확인한다.)

## VM 경계 목표 (1.2.x, `preview`)

1.2.x의 VM 구조에서 INTENT_legacy D33이 허물기로 한 경계를 하나씩 줄인다. 순서는 소유자가 정한다.

| 경계 | 지금 | 다음 일 | 근거 |
|---|---|---|---|
| 시스템 이미지의 게스트 페이지 캐시 | DAX 구현됨, 기본 꺼짐(`direct_mapped_images`), PC에서 재지 않음 | 소유자 PC에서 켜고 끈 상태의 게스트 캐시, vmmem 상주, private를 견주고 기본값을 정한다(Q12) | RESEARCH R39, R61 |
| 그래픽 메모리 복사 | 장치 거부와 대체 경로 복사를 고치는 중(#1264, #1267) | PC에서 장치가 시작되는지, 대체 경로가 복사하지 않는지 확인 | SPEC_legacy PR-7 |
| 대기 중 백그라운드 | 재지 않음 | 모던 스탠바이 동안 VM이 멈추는지, 알람과 푸시가 오는지, 깨어난 뒤 시계를 소유자 PC에서 잰다 | INTENT_legacy D7, D33 |
| 이중 압축 | 조사 전 | 게스트 zram과 Windows 메모리 압축이 같은 페이지를 두 번 다루는지 잰다 | INTENT_legacy D33 |
| 장치 독점 | 조사 전 | 장치마다 호스트 앱과 동시에 쓸 수 있는지 표로 만든다 | INTENT_legacy D5, D33 |
| LAN 기기 찾기와 네트워크 전환 | NAT, 조사 전 | Cast, mDNS, 프린터 찾기와 Wi-Fi 전환 뒤 재연결을 잰다 | INTENT_legacy D33 |
| 공유 폴더 | 9P | 1.3.0의 새 구조에서 커널 프로세스가 호스트 파일을 직접 쓰면 이중 캐시가 사라진다 | SPEC_legacy FR-29, SPEC_legacy §7 |
| 앱별 자원 표시와 백그라운드 우선순위 | `dsa memory`가 일부를 보인다 | 백그라운드 cgroup을 호스트의 낮은 우선순위로 잇는 방법을 조사한다 | INTENT_legacy D8, D33 |

## 호스트 확장

| 항목 | 상태 | 근거 |
|---|---|---|
| macOS 호스트 | 개발 중, 출시 전. Windows 다음 대상이다 | INTENT D13, CHANGELOG 1.1.0 |
| Linux 호스트 | 개발 중, 출시 전. macOS 다음이다 | INTENT D13, CHANGELOG 1.1.0 |
| macOS와 Linux 패키징과 업데이트 | 명세는 있고 출시 전 | SPEC FR-15 |
| macOS에서 빠진 기능 | 별도 PR로 채운다 | ARCHITECTURE V7 |
| Android, WebAssembly 호스트 | 호스트로 정했다(2026-12-13). Android 호스트는 게스트 커널과 통과, WebAssembly는 wasm으로 빌드한 커널이다. 구현 전. 순서는 위 단계 12 | INTENT D1, D12, SPEC FR-49, FR-50 |
| iOS 호스트 | 조사 중(2026-12-07 소유자 요청). Q17 | RESEARCH R76 |

## 나중으로 미룬 일

| 항목 | 시작 조건 | 근거 |
|---|---|---|
| 폰 VM 백엔드 (옛 M10) | 1.0(옛 M9) 뒤. 폰 하나에서 USB 왕복 시간을 재는 것부터 | INTENT_legacy D26, SPEC_legacy FR-33, RESEARCH R21 |
| 공유 메모리의 다음 대상 | 카메라 프레임, 큰 클립보드와 끌어 놓기 파일, 오디오 버퍼. 소유자 합의 뒤 | SPEC PR-7 |
| HWUI Skia 명령 원격 | 선택적 개선 | INTENT D4 |
| `dxil.dll` 배포 | 소유자가 오픈 소스 구성의 예외를 허락할 때 | INTENT D4, NFR-7 |
| winget과 Microsoft Store 배포, 릴리스 코드 서명 | 소유자가 다시 시작할 때. 서명 공급자(Q7)부터 정한다 | SPEC FR-37, RESEARCH R74 |
| Linux 패키지 저장소(apt, dnf) 공개 | 소유자가 다시 시작할 때. 서명 키 시크릿 `DSA_REPO_GPG_KEY`를 넣는 것부터 한다. GitHub Pages는 이미 https다. 그때까지 Linux 패키지는 저장소를 등록하지 않고, 새 버전은 릴리스에서 받는다 | INTENT D22, SPEC FR-15 |
| 옮긴 디스크의 `/data` 줄이기 | 볼륨 크기로 커진 1.1.0 이전 디스크의 그룹 메모리(약 1 MiB)와 비트맵 캐시가 문제로 재어질 때. 오프라인 `resize2fs`와 undo 파일 | INTENT_legacy D31, SPEC_legacy NFR-9, RESEARCH R78 |
| 놓인 위젯의 앱을 Doze에서 계속 허용하기 | 새 구조에서 Doze를 어떻게 다룰지 정해진 뒤. 지금은 `Session::add_widget`이 Doze를 건드리지 않아 위젯을 둔 앱의 네트워크가 막힌다(이슈 1263의 남는 원인) | SPEC FR-12 |
| Linux와 macOS 호스트의 디스크 따라가기 | Windows의 대안 C가 PC에서 확인된 뒤. core의 볼륨 값과 bootconfig를 두 호스트가 넘기기만 하면 된다 | INTENT_legacy D31, D9, SPEC_legacy NFR-9 |

## 정해 주셔야 할 것

| ID | 질문 | 근거 |
|---|---|---|
| Q4 | Google 서비스 대안(microG)을 선택지로 줄지. Play 설치 도구(FR-32)와 대체 스토어(FR-41)는 이미 있다 | SPEC FR-32, FR-41 |
| Q7 | 창 프로그램의 코드 서명: 방식(후보 1, 2)과 설치 위치. 인증서는 SignPath Foundation으로 정했고 아직 신청하지 않았다. 신청 전에 할 일: 코드 서명 정책 페이지 | SPEC FR-37, RESEARCH R74 |
| Q8 | 파일 공유의 macOS와 Linux 수용 기준 | SPEC FR-29 |
| Q9 | 공유 메모리의 다음 대상과 순서 | SPEC PR-7 |
| Q10 | 이미지 설정 규칙, 메모리 최대치, 메모리 증가 실패, 업데이트 저장소가 열리지 않을 때 | ARCHITECTURE V2~V5 |
| Q12 | 시스템 디스크에서 DAX를 유지할지(1.2.x VM 구조) | RESEARCH R61 |
| Q13 | `rkp_only=0` 키 생성을 SPEC 항목으로 둘지 | RESEARCH R66 |
| Q14 | 프레임워크 소스 빌드를 CI로 하는 메모리 3단계 | RESEARCH R7 |
| Q15 | 포인터 입력 기준이 첫 화면 변화인지 새 화면인지 | RESEARCH (FR-5) |
| Q17 | 게스트는 Mac, PC, 폰에서 돌고 iPad는 창만 맡는 원격 모양을 iOS 호스트로 인정할지 | RESEARCH R76 |
| Q18 | WebAssembly 호스트가 항상 켜져 있지 못하는 것을 받아들일지, 받아들이면 그 호스트의 목표는 무엇인지 | RESEARCH R76, INTENT D7 |
| Q19 | WebAssembly에서 Vulkan을 WebGPU 위에서 실행하는 것이 D4에 맞는지 | RESEARCH R76, INTENT D4 |
| Q20 | Android, iOS, WebAssembly 호스트와 폰 VM 백엔드(옛 D26)의 순서 | RESEARCH R76 |
| Q24 | 새 구조에서 폰 VM 백엔드(INTENT_legacy D26, SPEC_legacy FR-33)를 어떻게 할지 | INTENT_legacy D26 |
| Q25 | macOS의 TCC 동의(파일, 카메라, 마이크)가 어느 프로세스에 붙을지 | SPEC FR-26, FR-29 |
| Q27 | 새 구조에서 Doze를 강제하지 않을지. 메모리를 돌려받는 이유는 사라지고, 창 없는 앱의 CPU와 네트워크를 묶는 이유만 남는다. 창 없이 30분씩 네 구간을 잰 값은 강제할 때 코어 하나의 2.1~2.9%와 받은 양 19~40 KiB, 강제하지 않을 때 5.9~7.3%와 4.5~8.8 MiB다(R105의 둘째 측정). 이 값은 VM 구조에서 잰 것이라, 새 구조가 돌 때 다시 재고 정한다(2026-12-14 소유자 결정). 그때까지는 강제한다. 강제하지 않기로 하면 INTENT D7과 SPEC FR-10을 고치고, FR-12의 놓인 위젯 문장은 저절로 충족된다 | RESEARCH R105, INTENT D7, SPEC FR-10, FR-12 |
| Q30 | GitHub의 Windows Server 2025 러너에서, 격리 칸에서 뗀 페이지가 그 뒤에 만든 가상 프로세서에 남는다(`fr48_a_write_to_a_shared_page_lands_in_a_private_copy`가 그 러너에서만 실패한다). 원인을 모른다. 격리 칸의 경계(FR-52)에 닿으므로 시험을 고치거나 건너뛰지 않고 실패로 둔다. 가상 머신이 아닌 Windows 11 24H2에서 일어나는지 재고, 일어나면 프로세서를 미리 만들어 두는 식으로 막는다. | RESEARCH R109 |
| Q32 | Linux 호스트에서 게스트 파일의 자리를 무엇으로 만들지(FUSE가 후보다). Windows는 WinFsp, macOS는 FSKit(macOS 26 이상)으로 정했다. 남은 확인: `\\dsx` 자체에서 설치한 운영체제의 목록이 보이게 하는 방법, 탐색기와 VS Code 창에서의 동작, FSKit의 속도 | SPEC FR-29, RESEARCH R123 |
| Q34 | 새 구조에서 앱에 PC의 실제 연결(LAN 주소, 종류, SSID)을 보이는 일. 커널에 네트워크 장치를 두지 않고 질문에만 답하는 방법을 찾았다(RESEARCH R140). FR-28에 예외가 필요 없어 이 방법으로 만든다. 돌려 보았을 때 이 방법으로 되지 않는 앱이 있으면, 그때 표시용 장치를 둘지 묻는다 | SPEC FR-28 |

## 지난 마일스톤

M0부터 M9까지는 1.0.0(2026-11-16)으로 끝났다. 무엇이 들어갔는지는 CHANGELOG에 있다. M10(폰 VM 백엔드)은 위 "나중으로 미룬 일"로 옮겼다.
