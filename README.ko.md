<h1 align="center">
  <a href="https://krill.page"><img src="https://krill.page/icon-192.png" alt="Krill" width="56" valign="middle" /></a> Krill
</h1>

<p align="center">
  <a href="https://github.com/craftowen/krill/stargazers"><img src="https://img.shields.io/github/stars/craftowen/krill?style=flat&amp;label=%E2%98%85&amp;color=ff5238" alt="GitHub 스타" /></a>
  <a href="https://github.com/craftowen/krill/releases/latest"><img src="https://img.shields.io/github/v/release/craftowen/krill?style=flat&amp;color=2a3040" alt="최신 릴리스" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-3b82f6?style=flat" alt="라이선스: Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/macOS%20Apple%20Silicon%20%7C%20Windows%20x64%20%7C%20Mobile%20PWA-10b981?style=flat" alt="지원 플랫폼: macOS Apple Silicon, Windows x64 프리뷰, 모바일 PWA" />
</p>

<p align="center">
  <sub><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a> · <a href="https://krill.page">웹사이트</a> · <a href="https://krill.page/docs">CLI 레퍼런스</a> · <a href="GETTING_STARTED.ko.md">첫 실행 가이드</a> · <a href="https://github.com/craftowen/krill/releases/latest">릴리스 다운로드</a></sub>
</p>

<p align="center">
  <strong>코딩 에이전트 여러 개를 나란히 돌리는 네이티브 앱 — Electron도 웹뷰도 없습니다.</strong><br/>
  Claude Code, Codex, Antigravity, Cursor, OpenCode마다 Git 워크트리와 터미널을 따로 줍니다. 에이전트가 일하는 중에도 채팅으로 개입하고, 긴 작업은 봇에게 맡기고, 폰으로 확인하세요.
</p>

<p align="center">
  <a href="https://krill.page"><img src="https://krill.page/krill-demo.gif" alt="Krill 0.4.3 데모: 워크트리 3개 병렬 실행, 작업 중 채팅 후속 지시, 폰 PWA에서 봇 확인" width="960" /></a>
  <br/>
  <sub>샘플 저장소에서 찍은 30초 데모(Krill 0.4.3): 워크트리 3개 병렬 실행 → 작업 중 채팅으로 후속 지시 → 폰 PWA에서 봇 확인. <a href="https://krill.page/krill-demo.mp4">MP4</a></sub>
</p>

- **에이전트가 돌고 있어도 채팅창에서 바로 개입합니다.** 작업 중 모델 변경, 후속 명령, `Esc` 중단. 한도에 걸려도 배너에서 한 번 눌러 계정을 바꾸면 작업이 이어집니다.
- **에이전트를 봇처럼 맡겨 두고, 폰으로 확인합니다.** 봇은 재부팅 뒤에도 복구되고 기다리는 이유를 알려 줍니다. 폰 PWA는 하단 5탭과 로컬 음성 입력을 지원합니다.
- **Windows에서 한글로 제대로 쓰는 에이전트 작업 공간.** 한글 IME 조합 보호, 콘솔 창 깜빡임 없음, 한국어 설치기. 무료 오픈소스(Apache-2.0)입니다.

---

## 왜 Orca(Electron)나 `tmux` 대신 Krill인가요?

[Orca](https://github.com/stablyai/orca) 같은 에이전트 워크스페이스도 이미 앱을 껐다 켜도 터미널 세션을 유지하고 Git 워크트리를 관리합니다. **앱을 닫아도 세션이 살아남는 것은 기본 조건이지, Orca 대비 차별점이 아닙니다.**

진짜 차이는 **자원 효율과 프로세스 구조**입니다. Orca는 Electron(Chromium + Node.js) 기반이라 본체·GPU·렌더러·데몬 프로세스가 따로 뜹니다. Krill은 같은 병렬 에이전트 워크플로우를 **순수 Rust(`gpui`) 단일 UI 프로세스**로 구현해 보이는 칸만 데몬에 화면을 연결하고, 터미널 상태는 가벼운 데몬(`krilld`) 한 곳에 두며, PTY 디스크립터는 panic 없는 부모 프로세스(`krill-holder`)가 따로 쥐어 데몬이 죽거나 업그레이드돼도 세션을 지킵니다.

### 실측: Krill 0.4.3 vs Orca 1.4.283 (2026-11-30, 화면 켬)

| 지표 (터미널 10개, 3회 중앙값) | Krill 0.4.3 | Orca 1.4.283 | Krill / Orca |
|---|---:|---:|---|
| 메모리 (`phys_footprint`, 앱+데몬 전 프로세스 합산) | **137.4 MiB** | 1,208.5 MiB | 약 9분의 1 |
| 유휴 CPU (출력 후 30초 평균, 화면 켬) | **3.4%** | 50.2% | 약 15분의 1 |
| 설치 크기 (`.app` 번들) | **168.8 MiB** | 662.9 MiB | 약 4분의 1 |

<details>
<summary><strong>측정 조건</strong></summary>

- Mac mini(Apple M6, 32 GB, macOS 27.2.1), 화면 켬·잠금 해제. Krill 0.4.3은 `/Applications` 설치본, Orca 1.4.283은 최신 GitHub 릴리스(arm64 zip, 업데이트 매니페스트와 SHA-512 일치)를 수정 없이 실행했습니다.
- 실행마다 새 격리 프로필, `1200×760pt` 창, 같은 1커밋 Git 저장소에 로그인 셸 탭 10개(1개만 보임). 탭마다 20,000줄(한글·ANSI 색·120열 초과, 약 2.8MB)을 출력한 뒤 대기합니다.
- 출력 30초 뒤 `phys_footprint`를 5초 간격 3번 재 프로세스별 중앙값을 앱·헬퍼·GPU·렌더러·데몬 전체에 대해 합산하고, 이어서 30초 유휴 CPU를 잽니다. 로그인 셸과 출력 생성기는 양쪽 모두 뺐고, 에이전트 프로세스는 두 앱에서 같으므로 넣지 않았습니다.
- 앱마다 3회, 순서를 번갈아 실행해 6/6회 유효. 공용 작업 머신(1분 load average 3.1~5.0)이라 CPU는 메모리보다 흔들릴 수 있습니다.

</details>

---

## 핵심 기능

<table>
<tr>
<td width="50%" valign="top">

### 1. 에이전트가 돌고 있어도 채팅창에서 바로 개입
에이전트 세션은 터미널 옆 채팅으로 열립니다. 에이전트가 작업하는 중에도 후속 명령을 보내고, 모델과 사고 수준을 바꾸고, `Esc`로 턴을 멈출 수 있습니다. 한도에 걸리면 배너에서 한 번 눌러 계정을 바꾸고, 멈췄던 작업은 자동으로 이어집니다.

<a href="https://krill.page/shot-chat.png"><img src="https://krill.page/shot-chat.png" alt="Claude Code가 작업하는 중에 후속 명령을 보낸 Krill 채팅 화면" width="100%" /></a>

</td>
<td width="50%" valign="top">

### 2. 에이전트를 봇처럼 맡겨 두기 (Bots)
봇에 폴더, 에이전트, 역할을 정해 사이드바에 두세요. 봇마다 채팅·그룹 채팅·템플릿이 있고, 사람이 필요하면 왜 기다리는지 표시하며, 재부팅 뒤에도 봇 세션이 복구됩니다.

<a href="https://krill.page/shot-bots.png"><img src="https://krill.page/shot-bots.png" alt="Krill Bots 사이드바와 봇 채팅 화면" width="100%" /></a>

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 3. 폰으로 확인하기 (모바일 PWA)
Mac·Windows 앱의 **설정 → 모바일**에서 QR 코드를 스캔하면 Relay·Tailscale 경로와 **ChaCha20-Poly1305**(`HKDF-SHA256`) 종단간 암호화로 보호되는 폰 웹 앱(PWA)이 열립니다. 하단 5탭(봇·프로젝트·할 일·사용량·설정)으로 작업을 확인하고, 데스크톱과 폰 모두 로컬 음성 입력으로 지시할 수 있습니다.

PC에서 릴레이 연결을 고를 때만 Google 로그인이 필요합니다. 폰은 QR 페어링이나 저장된 기기 키로 인증합니다. [모바일 연결 안내 →](https://krill.page/docs#mobile)

</td>
<td width="50%" valign="top">

<a href="https://krill.page/shot-mobile.png"><img src="https://krill.page/shot-mobile.png" alt="하단 5탭이 보이는 Krill 모바일 PWA" width="100%" /></a>

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 4. 앱이 꺼져도 살아 있는 세션
앱을 닫거나 재시작·업데이트해도 백그라운드에서 에이전트가 계속 작업합니다. 다시 열거나 `krill attach <id>`로 붙으면 키프레임과 `zstd` 세그먼트 기록을 이어 붙이며, 보존 한도를 넘긴 구간은 명시적으로 `Gap` 표시합니다.

[아키텍처 §4.1 →](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범)

</td>
<td width="50%" valign="top">

### 5. 병렬 Git 워크트리 &amp; 내장 Diff 리뷰
사이드바나 `krill worktree new`로 작업마다 격리된 Git 워크트리를 만들고, 저장소 setup 스크립트를 검토 후 실행합니다. 터미널 바로 옆 5개 탭(`Changes`, `Files`, `Search`, `Checks`, `History`)에서 변경 파일과 diff를 확인하고 줄 단위 코멘트를 남길 수 있습니다.

[첫 실행 가이드 →](GETTING_STARTED.ko.md)

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 6. 기다리는 에이전트가 먼저 (`Needs You`)
내장 상태 훅(`krill hook install`)이 `working`, `waiting`, `done`, `blocked`, `idle`, `exited` 6가지 상태를 실시간으로 받아, 사람 판단이나 입력을 기다리는 에이전트를 **Needs You** 맨 위, macOS 알림, Dock 배지로 즉시 알려 줍니다.

[CLI 훅 문서 →](https://krill.page/docs#c-agents)

</td>
<td width="50%" valign="top">

### 7. 멀티 에이전트 작업 DAG &amp; 결정 게이트
코디네이터 에이전트가 의존성 있는 작업을 나누고(`krill orchestration run-create`, `task-create`) 각 워커를 별도 워크트리에서 기동(`worker-start`)합니다. 블로킹 질문·답변(`ask`/`reply`)과 사람 승인 게이트(`gate-create`)로 안전하게 협업합니다.

[오케스트레이션 문서 →](https://krill.page/docs#c-orch)

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 8. 아티팩트 1클릭 링크 공유 (`share.krill.page`)
에이전트가 작성한 HTML 보고서, 차트, Markdown 문서를 `krill artifacts share` 명령 한 줄로 샌드박스 공개 링크(보관 기한 설정 가능·무기한 포함, 최대 10 MiB)로 발행하고, 같은 링크를 업데이트하거나 회수합니다.

[아티팩트 가이드 →](docs/ARTIFACTS.md#korean)

</td>
<td width="50%" valign="top">

### 9. Windows에서 한글로 제대로
Windows x64 프리뷰는 터미널과 채팅에서 한글 IME 조합을 보호하고, 백그라운드 Git 작업에 콘솔 창이 깜빡이지 않으며, 한국어·영어 설치기를 제공합니다.

[Windows 패키징 →](packaging/windows/README.md)

</td>
</tr>
</table>

**기본 내장된 부가 기능:**

- **GUI 없이 동작하는 `krill` CLI &amp; SSH 원격 호스트** — 단일 바이너리가 데몬에 직접 붙어 세션 생성·입출력·`attach`·맥락 인계(`krill handoff`)를 수행하며, 지원되는 원격 Mac 호스트(`krill --host user@host`)도 제어합니다.
- **멀티 계정 관리 및 수동 전환 (`krill account`)** — 여러 에이전트 계정의 사용량을 확인하고 원하는 계정으로 직접 전환합니다. 한도 배너에서는 한 번 눌러 전환합니다.
- **UTC Cron 예약 실행 (`krill schedule`)** — 반복 에이전트 작업을 스케줄에 맞춰 자동 실행합니다([스케줄링 문서](docs/SCHEDULING.md#korean)).
- **45종 터미널 테마 &amp; 퍼스트클래스 한글 IME** — **Krill Deep**을 포함한 Krill 테마 15종과 Orca 호환 기본 테마 30종(Ghostty·Warp 테마 가져오기 지원)와 전용 한글 조합 상태기계(`krill-term`)를 내장합니다.
- **빠른 열기 &amp; 워크스페이스 컨텍스트** — 워크트리, 세션, 파일, 로컬 서버 포트(`krill ports`), 참고 URL(`krill reference`)을 빠르게 탐색합니다.

---

## 지원 에이전트

**모든 CLI 에이전트 및 터미널 TUI**와 함께 작동합니다 — 터미널에서 도는 프로그램이라면 Krill의 PTY 보호를 받습니다. 아래 에이전트는 전용 프로필과 상태 훅(`krill hook install`)을 기본 내장합니다:

<p>
  <kbd>Claude Code</kbd> &nbsp;
  <kbd>OpenAI Codex</kbd> &nbsp;
  <kbd>Antigravity (agy)</kbd> &nbsp;
  <kbd>Cursor CLI</kbd> &nbsp;
  <kbd>OpenCode</kbd> &nbsp;
  <kbd>+ 모든 셸 · 개발 서버 · TUI</kbd>
</p>

---

## 릴리스 설치

바이너리 설치에는 Rust·소스 빌드가 필요하지 않습니다. 에이전트는 별도로 설치·인증해야 하며 구독·인증 정보는 포함되지 않습니다. Git 워크트리에는 Git이 필요합니다.

사용 통계는 별도 동의창 없이 기본 활성화됩니다. 무작위 설치 ID·최초 실행·앱 실행·일별 입력 활동·버전·OS·아키텍처를 집계하며, 프롬프트·터미널 출력·명령·프로젝트 경로·계정 정보는 제외합니다. `krill telemetry disable` 또는 `DO_NOT_TRACK=1`로 수집을 끌 수 있습니다. 전송 상태와 운영자 설정은 [사용 통계 안내](services/telemetry/CLIENT.md)를 참고합니다. 오류 보고는 별도 설정이며 기본 꺼짐입니다.

### Apple Silicon Mac (`arm64`)

Bash·`curl`·Python 3·macOS 기본 압축 및 서명 도구가 필요합니다. 설치기는 `/Applications/Krill.app`을 설치하고 `~/.local/bin/krill`을 연결한 뒤 앱을 엽니다:

```sh
curl -fsSL https://krill.page/install.sh -o /tmp/krill-install.sh
# 내용을 검토한 뒤 실행합니다.
bash /tmp/krill-install.sh
export PATH="$HOME/.local/bin:$PATH"
krill --help
```

macOS 릴리스는 **공증되지 않았습니다**. 설치기는 체크섬·앱 서명을 검사하고 다운로드 격리 속성을 제거합니다. 로컬·ad-hoc 서명이 유효하다고 Apple Developer ID 승인을 받은 것은 아닙니다.

### Windows (`x64` 프리뷰)

PowerShell에서 설치기를 내려받아 검토하고 실행합니다:

```powershell
Invoke-WebRequest https://krill.page/install.ps1 -OutFile "$env:TEMP\krill-install.ps1"
Get-Content "$env:TEMP\krill-install.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\krill-install.ps1"
```

ZIP SHA-256 검사 뒤 `%LOCALAPPDATA%\Programs\Krill`에 설치하고 시작 메뉴·사용자 `PATH`를 등록하며 앱을 엽니다. 새 터미널에서 `krill --help`를 확인합니다. Windows Authenticode 서명은 아직 준비 중입니다. 체크섬·업데이트 서명 검사가 신뢰된 게시자 서명을 뜻하지는 않습니다.

[최신 릴리스 자산](https://github.com/craftowen/krill/releases/latest)에서 선택한 버전의 파일을 확인합니다. [macOS 패키징](packaging/README.md)·[Windows 패키징](packaging/windows/README.md)에 세부 절차가 있습니다. Homebrew 도구는 개인 tap 조립용이며 공식 Homebrew 설치 명령은 제공하지 않습니다.

### 지원 플랫폼 범위

| 플랫폼 | 현재 범위 | 설치 |
|---|---|---|
| **macOS Apple Silicon (`arm64`)** | 주 데스크톱 플랫폼 | 릴리스 앱·CLI 또는 소스 빌드 |
| **Windows `x64`** | 네이티브 데스크톱 프리뷰. Windows Server VM 기록 외에 데스크톱 GUI·대화형 로그온·절전·재부팅 검증이 더 필요 | 릴리스 ZIP·PowerShell 설치기 |
| **모바일 (iOS / Android)** | QR 코드로 페어링하는 모바일 웹 앱(PWA, Relay·Tailscale + ChaCha20-Poly1305 종단간 암호화) | Mac·Windows 앱 **설정 → 모바일**에서 QR 스캔(앱 스토어 앱 아님) |
| **Intel Mac (`x86_64`)** | 이번 공개 프리뷰에서 미지원 | 지원 번들·소스 설치를 약속하지 않음 |
| **Windows 11 ARM64** | Windows 11 x64 에뮬레이션으로 `x64` 패키지 실행. 네이티브 ARM64 빌드 없음 | 같은 Windows 릴리스 ZIP·PowerShell 설치기 |
| **Windows 10 on ARM·32비트 Windows** | 미지원 | 릴리스 패키지 없음 |

플랫폼별 장애 보장과 검증 범위는 [ARCHITECTURE §4.1](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범)을 따릅니다.

---

## 첫 성공

1. 앱의 **폴더 열기…**로 로컬 Git 저장소를 엽니다. 첫 실행 시 OS 언어를 자동으로 따르며(비한국어 시스템은 영어), 언제든 **설정 → 모양 → 언어**에서 바꿀 수 있습니다.
2. **새 세션**(`+`) 메뉴에서 **터미널** 또는 설치·인증한 Claude Code·Codex 등의 에이전트를 선택합니다.
3. 사이드바의 **새 워크트리**에서 고유한 이름으로 **만들기**를 누릅니다. setup은 내용을 확인해 승인하거나 **setup 건너뛰기**를 선택합니다. 두 번째 에이전트를 실행합니다.
4. `krill ls`로 세션 ID를 기록합니다. 탭을 남겨 둔 채 앱을 종료·재실행하고 같은 세션에 다시 연결되는지 확인합니다. 탭·칸을 명시적으로 닫으면 해당 세션이 종료됩니다.

복사해 실행할 수 있는 CLI 예제와 소스 빌드는 [첫 실행 가이드](GETTING_STARTED.ko.md)를 따릅니다.

---

## 장애별 보장

| 상황 | 실행 중인 에이전트 | 출력·복구 |
|---|---|---|
| **앱 종료·크래시·재시작** | 세션 서비스가 살아 있으면 계속 실행 | 같은 ID에 재연결. 기록 보존량은 유한하며 초과 시 `Gap` 가능 |
| **`krilld` 크래시** | holder가 PTY·핸들을 보유해 생존 가능 | 읽었지만 저장하지 않은 바이트는 손실될 수 있으며 `Gap` 표시 |
| **holder·`krilld` 동시 소실 또는 재부팅** | 기존 프로세스 종료 | 저장된 기록은 실행 중인 프로세스가 아니며 에이전트 대화 재개는 별도 동작 |

앱 재시작 연속성을 모든 장애에서의 데이터 무손실로 해석하면 안 됩니다. 플랫폼별 복구 및 검증 한계는 [장애별 규범](docs/ARCHITECTURE.md#41-장애별-보장-범위-규범)을 참고합니다.

---

## 개발·기여·라이선스

소스 빌드는 Apple Silicon Mac의 Rust 1.98 이상·Git·Command Line Tools가 필요하고, 패키징에는 Python 3이 필요합니다. 로컬 실행에 전체 Xcode·Apple Developer 가입은 필요하지 않습니다. [소스 빌드](GETTING_STARTED.ko.md#macos-소스-빌드)를 따릅니다.

검사는 [기여 안내](CONTRIBUTING.ko.md)의 변경 범위별 절차를 따릅니다. Markdown만 바뀌면 `git diff --check`이며 전체 `scripts/check.sh`는 최종 릴리스 후보의 게이트입니다. [보안 신고](SECURITY.ko.md) · [행동 강령](CODE_OF_CONDUCT.ko.md).

[아키텍처](docs/ARCHITECTURE.md) · [로드맵](docs/ROADMAP.md) · [코드 규칙](docs/CONVENTIONS.md) · [디자인 시스템](docs/STYLEGUIDE.md).

Apache-2.0 ([LICENSE](LICENSE), Copyright 2026 Krill contributors). [서드파티 고지](THIRD_PARTY_NOTICES.md)·[라이선스 기록](docs/licensing/README.md)을 참고합니다. 기여 시 Zed `terminal`·`terminal_view`(GPL-3.0) 코드는 읽거나 복사하지 않으며, 허용된 Orca 소스 차용에는 출처·저작권을 표기합니다.
