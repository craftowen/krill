# Krill UI 디자인 시스템 & 스타일 가이드 (STYLEGUIDE)

이 문서는 Krill 데스크톱 UI(`crates/krill-ui`, `crates/krill-app-core`, `crates/krill-app-shell`, `crates/krill-bots-ui`, `crates/krill-app`)의 **시각 디자인·컴포넌트 선택·화면 전환·UX 규범**을 정의한다. 시스템 아키텍처는 [docs/ARCHITECTURE.md](ARCHITECTURE.md), 코드 규칙은 [docs/CONVENTIONS.md](CONVENTIONS.md)를 따른다.

근거 및 출처: Orca 레포지토리(`.ref/orca/docs/STYLEGUIDE.md`, `.ref/orca/src/renderer/src/assets/main.css`, `.ref/orca/src/renderer/src/components/ui/*`, `.ref/orca/src/shared/terminal-themes/defaults.ts`, Copyright (c) 2026 Lovecast Inc., MIT License)의 검증된 디자인 토큰·컴포넌트 문법·UX 원칙을 순수 Rust(`gpui` + `gpui-component`) 체계로 이식했다.

**Orca 패리티의 범위**: 레이아웃·치수·단축키·컴포넌트 문법은 Orca와 맞추는 것이 의도된 정책이다(Orca에서 넘어오는 사용자에게 익숙함이 곧 기능이다, `orca_parity_tokens` 테스트가 치수를 고정한다). **색·브랜드·카피 톤은 Krill 고유다** — 무채색 크롬의 심해 틴트, `preserve` 토큰, 코랄 브랜드 마크, 테이퍼드 코멧 링 스피너는 Orca에 없다.

---

## 1. 개요 및 시각 정체성 (Overview)

Krill은 여러 Git 워크트리와 폴더에 걸쳐 AI 코딩 에이전트를 끊김 없이 병렬 실행하는 macOS 데스크톱 앱이다. 앱이 죽거나 업데이트돼도 세션은 살아남는다. 시각적 정체성은 **심해의 고요 위 하나의 살아 있는 점**이다 — 크롬은 푸른 기 도는 심해 뉴트럴로 물러나고, 코랄은 Krill 자신(로고)에만, 상태색은 의미(에이전트 작업/질문/차단/완료, 파괴적 동작, Git 변경 장식)에만 쓰며, 세션 보존은 경고가 아닌 `preserve` 톤으로 보여 준다.

앱 화면의 대부분은 터미널 격자와 코드 에디터가 차지하므로 Krill 자체의 크롬은 뒤로 물러나 콘텐츠를 감싸는 액자 역할을 해야 한다.

확신이 서지 않을 때의 기본 원칙:
1. 유채색을 찾기 전에 **`muted` / `accent` / `border`**를 먼저 쓴다.
2. 16진수 색(`rgb(...)`, `hex(...)`)을 하드코딩하기 전에 **`crate::ui::palette(cx)`의 시맨틱 토큰**을 쓴다.
3. 커스텀 레이아웃을 새로 짜기 전에 **`crate::ui` 공용 프리미티브**와 **`gpui-component` 기본 위젯**을 먼저 쓴다.

---

## 2. 단일 진실 공급원 (Source of Truth)

| 영역 | Krill 정본 위치 (`crates/krill-ui/src/`) | Orca 참조 원본 (`.ref/orca/`) |
|---|---|---|
| 색 토큰·타이포그래피·간격·반경·크롬 상수 | [`ui/theme.rs`](../crates/krill-ui/src/ui/theme.rs) (`ui::*` 재노출) | `src/renderer/src/assets/main.css` (`:root`, `.dark`), `src/shared/terminal-themes/defaults.ts` |
| 공용 레이아웃·컴포넌트 프리미티브 | [`ui/primitives.rs`](../crates/krill-ui/src/ui/primitives.rs) (`ui::*` 재노출) | `src/renderer/src/components/ui/*`, `components/settings/SettingsFormControls.tsx`, `components/ShortcutKeyCombo.tsx` |
| 공식 AI 프로바이더·에이전트·Lucide 아이콘 | [`ui/icons.rs`](../crates/krill-ui/src/ui/icons.rs) | `src/renderer/src/components/status-bar/icons.tsx`, `src/renderer/src/lib/agent-icon-glyphs.tsx` |
| 에이전트 상태 글리프·스피너·워크트리 요약·계정 배지 | [`ui/status.rs`](../crates/krill-ui/src/ui/status.rs) | `AgentStateDot.tsx`, `AgentWorkingSpinner.tsx`, `worktree-card-compact-agents.tsx` |
| UI 디자인 규칙·UX 리뷰 기준 | 이 문서 (`docs/STYLEGUIDE.md`) | `docs/STYLEGUIDE.md` |

- **금지**: `crates/krill-ui/src/ui/`와 터미널 셀 렌더러(`crates/krill-app-core/src/terminal.rs`) 바깥에서 `gpui::rgb(...)`, `gpui::hsla(...)`, `gpui::black()`, `gpui::white()`, `gpui::transparent_black()`, `gpui::red()` / `green()` / `blue()` / `yellow()`, `ui::hex(...)`, `ui::hexa(...)`, 비수식 `hex(0x...)` / `hexa(0x...)`(임포트 우회)를 직접 호출하지 않는다. 그림자는 `.shadow_lg()`만 허용하고 `.shadow_xs()` / `.shadow_sm()` / `.shadow_md()` / `.shadow_xl()` / `.shadow_2xl()`을 쓰지 않는다.
- 새 시맨틱 색이나 치수가 필요하면 먼저 [`ui/theme.rs`](../crates/krill-ui/src/ui/theme.rs)의 `Palette`(`LIGHT`와 `DARK` 양쪽 모두) 또는 상수에 추가하고 이 문서에 기록한 뒤 사용한다.

---

## 3. 색 역할 및 시맨틱 토큰 (`Palette`)

모든 표면(surface) 토큰은 그 위에서 명도 대비를 만족하는 전경(`*_foreground`) 토큰과 쌍을 이룬다. 항상 쌍으로 함께 사용한다.

### 3.1 `Palette` 시맨틱 토큰 표 (`crate::ui::palette(cx)`)

| 토큰 필드 | Light (`LIGHT`) | Dark (`DARK`, 기존 심해) | 용도 (Use it for) | 금지 용도 (Don't use it for) |
|---|---|---|---|---|
| `background` / `foreground` | `#ffffff` / `#0a0a0a` | `#0b0d13` / `#fafafa` | 앱 기본 캔버스, 기본 본문 텍스트, 활성 탭 배경 | 카드, 팝오버, 사이드바(전용 토큰 사용) |
| `editor_surface` | `#ffffff` | `#1e1e1e` | 코드 에디터·마크다운 편집기 표면(다크 모드에서 캔버스보다 살짝 밝은 VS Code식 표면) | 일반 앱 크롬 |
| `card` / `card_foreground` | `#ffffff` / `#0a0a0a` | `#161a24` / `#fafafa` | 캔버스 위에 얹힌 설정 행·패널·그룹 상자(`ui::card`) | 기본 캔버스 자체 |
| `popover` / `popover_foreground` | `#ffffff` / `#0a0a0a` | `#161a24` / `#fafafa` | 떠 있는 메뉴, 드롭다운, Jump 팔레트, 중앙 모달 대화상자 | 인라인 고정 UI |
| `primary` / `primary_foreground` | `#171717` / `#fafafa` | `#e5e5e5` / `#171717` | 한 흐름에서 단 하나의 긍정 주 동작 버튼(저장, 생성, 확인) | 장식용 강조, 호버 배경, 보조 동작 |
| `secondary` / `secondary_foreground` | `#f3f4f7` / `#171717` | `#1f2430` / `#fafafa` | `primary` 옆에 놓이는 낮은 강조의 보조 버튼·보조 칩 | 주 긍정 동작 |
| `muted` / `muted_foreground` | `#f3f4f7` / `#646b78` | `#1f2430` / `#9aa3b5` | 보조 설명, 캡션, 플레이스홀더, 비활성 탭 글자, 키캡·코드 블록 배경 | 본문 텍스트, 주 동작 버튼 |
| `accent` / `accent_foreground` | `#eef0f4` / `#171717` | `#2a3040` / `#fafafa` | 고스트 버튼·목록 행·팔레트 항목의 호버/선택 배경 | 단색 채움 버튼(`secondary` 사용) |
| `destructive` / `destructive_foreground` | `#e40014` / `#fcf3f3` | `#ff6568` / `#fafafa` | 삭제·초기화·강제 종료 등 되돌릴 수 없는 파괴적 동작, 오류 배너/차단 상태 | 취소(Cancel)·닫기(Close) 버튼 |
| `border` | `#e4e7ec` | `rgba(255,255,255,0.08)` | 모든 1px 구분선: 카드 테두리, 섹션 구분선, 입력칸 외곽선 | 강한 포커스 강조(`ring` 사용) |
| `input` | `#e4e7ec` | `rgba(255,255,255,0.15)` | 입력 컨트롤(`Input`) 테두리·배경 | 폼 필드 바깥의 장식 |
| `ring` | `#6b7487` | `#7c869c` | 키보드 포커스 링, 활성 워크스페이스 칸 강조 테두리 | 상시 고정 테두리 |
| `sidebar` / `sidebar_foreground` | `#f6f7f9` / `#0a0a0a` | `#12151d` / `#fafafa` | 좌측 사이드바·통합 타이틀바·탭 바·워크스페이스 카드 무대 크롬 표면과 기본 글자 | 카드 안쪽 콘텐츠 표면 |
| `sidebar_primary` / `sidebar_primary_foreground` | `#171717` / `#fafafa` | `#1447e6` / `#fafafa` | 사이드바 주요 강조점, Git 이름 변경(Renamed/Copied) 배지 | 일반 본문 |
| `sidebar_accent` / `sidebar_accent_foreground` | `#e9ecf1` / `#171717` | `#222836` / `#fafafa` | 사이드바 내비게이션·세션 행 호버/선택 배경 | 사이드바 바깥의 패널 |
| `sidebar_border` / `sidebar_ring` | `#e4e7ec` / `#6b7487` | `rgba(255,255,255,0.07)` / `#7c869c` | 사이드바 내부 구분선 및 포커스 링 | 분할선(`split_divider` 사용) |
| `worktree_sidebar` / `worktree_sidebar_foreground` | `#f1f3f6` / `#0a0a0a` | `#232836` / `#fafafa` | 워크트리 카드/그룹 표면(다크 모드에서 `#0b0d13` 캔버스와 구분되는 리프트 표면) | 일반 설정 카드 |
| `worktree_sidebar_accent` / `worktree_sidebar_border` | `#e6e9ef` / `#e4e7ec` | `#2e3445` / `rgba(255,255,255,0.07)` | 워크트리 행 호버·상태 요약 알약 배경 및 테두리 | 사이드바 외부 |
| `success` | `#15803d` | `#86efac` | 에이전트 완료(`Done`), Git 추가(`A`/`??`), 정상 연결 상태 | 일반 장식 |
| `warning` / `warning_foreground` | `#ca8a04` / `#fafafa` | `#eab308` / `#171717` | 에이전트 작업 중(`Working` 노란 스피너), 주의 배너, Git 수정(`M`) | 질문 대기(`agent_question` 사용) |
| `agent_question` | `#ea580c` | `#f97316` | 에이전트가 사용자에게 질문/입력 대기 중(`Waiting`, 주황색 — 작업 중 노란색과 한눈에 구분) | 일반 경고 |
| `unread` | `#3b82f6` | `#60a5fa` | Projects와 접힌 Bots 아바타의 파란 안 읽음 표시 점(`ui::status::unread_alert_dot`, Orca `--unread`) | 에이전트 작업/질문 상태 |
| `preserve` | `#0369a1` | `#7dd3fc` | **Krill 고유.** 세션이 안전하게 보존·이어지는 중: 데몬 재연결 중(세션은 krill-holder가 보관), 탭 밖 분리 세션. 배경 틴트는 `.opacity(0.12)`, 테두리 `.opacity(0.3)` | 에이전트 상태(작업/질문/차단/완료), 조치가 필요한 경고·실패(`warning`·`destructive` 유지), 정상 연결(`success`) |
| `split_divider` / `split_divider_strong` | `#868690` / `#71717a` | `#71717a` / `#a1a1aa` | 터미널 분할선 기본 상태(`card` 대비 3:1 이상) 및 호버/드래그 강조 상태 | 일반 카드 테두리(`border` 사용) |

### 3.1.1 심해 틴트와 대비 기준

- 무채색 크롬(배경·사이드바·카드·팝오버·muted·accent·테두리·포커스 링)은 Orca의 순수 회색 대신 **Krill 심해 틴트**(남색 기, 색상각 약 220°)를 쓴다. 상태색(`success`·`warning`·`agent_question`·`destructive`), 탭 9색, Git 색, `primary`·`sidebar_primary`는 Orca 값 그대로다.
- **대비 회귀 테스트 (`text_tokens_meet_wcag_aa_on_every_surface`)**: 양 팔레트에서 `foreground`·`muted_foreground`가 `background`·`sidebar`·`card`·`popover`·`muted`·`accent`·`sidebar_accent`·`worktree_sidebar` 위에서 WCAG 대비 4.5:1 이상이고, `preserve`가 `background` 위 4.5:1 이상인지 계산해 단언한다.
- 최종 값 계산 결과(WCAG 상대휘도 공식, 2026-10-19):
  - 다크 `muted_foreground` `#9aa3b5`: background 7.66 · sidebar 7.20 · card/popover 6.86 · muted 6.12 · sidebar_accent 5.81 · worktree_sidebar 5.80 · accent 5.19.
  - 라이트 `muted_foreground` `#646b78`: background/card/popover 5.36 · sidebar 5.00 · muted 4.88 · worktree_sidebar 4.82 · accent 4.70 · sidebar_accent 4.53. (초안 `#666d7a`는 sidebar_accent 위 4.40이라 한 단계 어둡게 정했다.)
  - `foreground`: 다크 12.61(accent)~18.61(background), 라이트 16.72(sidebar_accent)~19.80(background).
  - `preserve`: 다크 `#7dd3fc` background 위 11.65, 라이트 `#0369a1` 흰 바탕 위 5.93.
- **포커스 링 비텍스트 대비 테스트 (`focus_ring_meets_non_text_contrast_on_workspace_surfaces`)**: 20개 모든 앱 테마(`DarkUiTheme::ALL` + `LightUiTheme::ALL`)에서 알파 합성된 `ring`이 `background`·`sidebar`·`editor_surface`·`card`·짝 터미널 배경 위에서 WCAG 비텍스트 대비 3.0:1 이상이고, `sidebar` 위에서 합성된 `border`와도 2.25:1 이상인지 단언한다(`LIGHT` `#6b7487`, `PAPER` `#756f63`, `DARK` `#7c869c`, `ABYSS` `#7a7a7a`).

### 3.2 특수 상태 상수 및 헬퍼 함수

- **`AGENT_UNREAD`** (`#f59e0b`, 호박색 `amber-500`): 미확인 완료 알림 벨·워크트리 미확인 점(`ui::status::unread_dot`).
- **`TRANSPARENT`** / **`ui::transparent()`**: 완전 투명(유휴 행 투명 테두리·겹침 마스크 등). `gpui::transparent_black()` 직접 호출 대신 사용한다.
- **`MODAL_BACKDROP`** (`rgba(0, 0, 0, 0.55)`): 창 중앙 모달 대화상자의 어두운 배경 스크림(`ui::modal_backdrop`).
- **에이전트 상태 색 (`ui::agent_state_color(state, cx)`)**:
  - `AgentState::Working` → `p.warning` (노랑 회전 스피너)
  - `AgentState::Waiting` → `p.agent_question` (주황 질문 아이콘)
  - `AgentState::Blocked` → `p.destructive` (빨강 승인/차단 질문 아이콘)
  - `AgentState::Done` → `p.success` (초록 체크 아이콘)
  - `AgentState::Exited | AgentState::Unknown` → `p.muted_foreground` (흐린 점)
- **Git 상태 색 (`ui::git_status_color(status, cx)`)**:
  - 추가/미추적 (`A`, `??`) → `p.success`
  - 수정 (`M`) → `p.warning`
  - 삭제/충돌 (`D`, `U`) → `p.destructive`
  - 이름 변경/복사 (`R`, `C`) → `p.sidebar_primary`
  - 그 외 → `p.muted_foreground`
  - **규칙**: `git_status_color`는 오직 Git 변경 상태 표시에만 쓴다.

### 3.3 목록 행(List Rows): 유휴·호버·선택·활성 규칙

사이드바 워크트리/세션 행, 설정 좌측 내비게이션, Jump 팔레트, 파일 트리 등 모든 목록 행은 아래 규칙을 따른다.

- **유휴(Idle)**: 투명 배경(부모 표면 색 그대로).
- **호버(Hover)**: 일반 패널/팝오버에서는 `p.accent`, 사이드바에서는 `p.sidebar_accent`(워크트리 묶음 내부는 `p.worktree_sidebar_accent`).
- **키보드 선택 / 현재 활성 행(Selected / Active)**: `p.accent` 또는 `p.sidebar_accent`를 사용한다. 임의의 `#ededed`나 `#333333` 같은 생 색상을 발명하지 않는다.
- **색상 틴트(Color Mixing)**: 강조 배경이나 옅은 테두리가 필요할 때는 새 hex를 만들지 않고 시맨틱 토큰에 `.opacity(...)`를 입힌다(예: 오류 배너 배경 `p.destructive.opacity(0.1)`, 테두리 `p.destructive.opacity(0.3)`).

### 3.4 터미널 팔레트와 테마 카탈로그 (`TERMINAL_DARK` / `TERMINAL_LIGHT` / `BUILTIN_TERMINAL_THEMES`)

- 다크 모드 기본: `TERMINAL_DARK` = **`Tokyo Night`** (`DEFAULT_TERMINAL_THEME_DARK`, 배경 `#1a1b26`, 전경 `#c0caf5`, 커서 `#c0caf5`, Tokyo Night ANSI 16색). 데몬이 앱 테마를 받기 전 색 질의(OSC 10/11/12/4)에 답하는 `krill_proto::theme::DEFAULT`와 같은 값이다 — 두 값이 어긋나면 에이전트가 실제와 다른 배경을 보고 색을 고른다. 배경이 어두워 OSC 11 응답은 계속 다크로 판정된다.
- 기존 심해는 `TERMINAL_DEEP` / `Krill Deep`으로 계속 선택할 수 있다(배경 `#10131b`, 전경 `#ffffff`, 코랄 커서 `#ff5238`). 저장된 테마 이름과 색은 유지한다.
- `TERMINAL_GHOSTTY_DARK`: Orca `Ghostty Default Style Dark`(배경 `#282c34`, 전경·커서 `#ffffff`). 내장 카탈로그에 선택지로 남긴다.
- 라이트 모드 기본: `TERMINAL_LIGHT` = **`Krill Paper`** (`DEFAULT_TERMINAL_THEME_LIGHT`, 배경 `#fbf9f4`, 전경 `#24211d`, 커서 `#e5482f`). Orca `Builtin Tango Light`(`TERMINAL_TANGO_LIGHT`, 배경 `#ffffff`, 전경 `#000000`)는 `기본`(`LIGHT`) 앱 테마의 짝으로 내장 카탈로그에 유지한다.
- 내장 카탈로그(`ui::BUILTIN_TERMINAL_THEMES`, [`ui/terminal_themes.rs`](../crates/krill-ui/src/ui/terminal_themes.rs): Krill 15종 + Orca 내장 30종 + `GitHub Dark`)와 사용자가 가져온 Ghostty·Warp 테마(`CustomTerminalTheme`)는 `ui::terminal_theme(cx)` / `ui::terminal_theme_for_mode(mode, settings)`로만 해석한다. 라이트 모드는 `terminal_use_separate_light_theme`(기본 켜짐)가 꺼져 있으면 다크 테마를 그대로 쓴다.
- 설정 화면의 테마 스와치·미리보기처럼 터미널 `Rgb` 색을 UI 요소에 입힐 때는 생 색상 대신 `ui::terminal_rgb_hsla(rgb)`를 쓴다.
- 터미널 칸 여백은 셀 배경과 일치하도록 `ui::terminal_surface(theme)` 또는 투명도 설정(`50..=100%`)이 반영된 `ui::terminal_surface_alpha(theme, opacity_pct)`를 쓴다. 메인 창의 워크스페이스 카드 무대 배경은 동일한 불투명도 규칙을 `palette.sidebar`에 적용하는 `ui::workspace_surface_alpha(palette, opacity_pct)` 또는 애플 글래스 헬퍼(`ui::smoked_glass_chrome`·`ui::smoked_glass_stage`·`ui::smoked_glass_statusbar`·`ui::smoked_glass_header_sheen`·`ui::smoked_glass_bevel`·`ui::smoked_glass_border`·`ui::smoked_glass_card`·`ui::smoked_glass_segment_track`·`ui::smoked_glass_popover`)를 쓴다. 설정 > 모양의 `창 스타일`(`글래스` 기본 / `클래식`)로 전환할 수 있으며, `글래스` 모드에서는 크롬을 단일 레이어 56~64% 반투명 유리(카드 무대 바깥 틈 28~36%)와 상단 스펙큘러 베벨로, 터미널 카드를 82% 고대비 훈제 유리로 그려 macOS 네이티브 바이브런시와 가독성을 함께 지킨다. `클래식` 모드에서는 불투명 단색 크롬을 사용한다.

### 3.5 앱 테마 (`DarkUiTheme` / `LightUiTheme`)

- 앱 색 조합은 다크·라이트 모드마다 하나씩 고른다(설정 > 일반 > 모양 · 인터페이스의 `다크 테마`·`라이트 테마`, 설정 키 `ui_theme_dark`·`ui_theme_light`). 모드 선택(다크·라이트·시스템, 기본 다크)은 그대로 `theme`이 맡는다.
- 다크 기본은 **자정**(`MIDNIGHT`, GitHub Primer 다크 색으로 사이드바·탭바·터미널이 한 면), 라이트 기본은 **종이**(`PAPER`)다. 설정 파일에 `ui_theme_dark`가 이미 저장된 사용자는 저장된 값을 그대로 쓴다. 다크 목록: 자정(`MIDNIGHT`) · 야광(`TOKYO_NIGHT`) · 모카(`MOCHA`) · 들장미(`ROSE_PINE`) · 해구(`TRENCH`) · 흑연(`GRAPHITE`) · 해송(`PINE`) · 자수정(`AMETHYST`) · 이탄(`PEAT`) · 황혼(`DUSK`) · 심해(`DARK`, 기존 색 유지) · 심연(`ABYSS`) · 조수(`TIDEPOOL`) · 발광(`GLOW`). 라이트 목록: 종이(`PAPER`) · 기본(`LIGHT`, 기존 색 유지) · 월광 · 석회 · 청자 · 빙하.
- 선택지가 4개를 넘는 테마 목록은 `DropdownMenu` / `PopupMenuItem`으로 표시하며 현재 항목에 체크하고 트리거에는 드롭다운 화살표를 둔다. 모드(다크·라이트·시스템)는 기존 세그먼트 컨트롤을 유지한다.
- 새 팔레트는 [`ui/app_themes.rs`](../crates/krill-ui/src/ui/app_themes.rs)에 둔다. 공통 `Palette`의 의미·치수는 그대로다.

| 테마 | 상수 | 앱 배경 | 사이드바 | 짝 터미널 |
|---|---|---|---|---|
| 야광 | `TOKYO_NIGHT` | `#1a1b26` | `#16161e` | `Tokyo Night` |
| 모카 | `MOCHA` | `#1e1e2e` | `#181825` | `Catppuccin Mocha` |
| 들장미 | `ROSE_PINE` | `#191724` | `#14121d` | `Rose Pine` |
| 흑연 | `GRAPHITE` | `#131518` | `#101114` | `Krill Graphite` |
| 해구 | `TRENCH` | `#071923` | `#0c2230` | `Krill Trench` |
| 해송 | `PINE` | `#111d18` | `#172820` | `Krill Pine` |
| 자수정 | `AMETHYST` | `#201828` | `#291f33` | `Krill Amethyst` |
| 이탄 | `PEAT` | `#231e19` | `#2c261f` | `Krill Peat` |
| 월광 | `MOONLIGHT` | `#f6f6f8` | `#eeeef1` | `Krill Moonlight` |
| 석회 | `LIMESTONE` | `#f3f2ec` | `#e9e8df` | `Krill Limestone` |
| 청자 | `CELADON` | `#f0f6f1` | `#e4eee7` | `Krill Celadon` |
| 빙하 | `GLACIER` | `#f0f5f9` | `#e3edf4` | `Krill Glacier` |
| 황혼 | `DUSK` | `#211d27` | `#292330` | `Krill Dusk` |
| 자정 | `MIDNIGHT` | `#0d1117` | `#0d1117` | `GitHub Dark` |

- 테마는 `Palette` 값만 바꾼다. 반경·간격·글자 크기 상수는 모든 테마가 같다. 새 테마도 `Palette` 상수 하나와 짝 터미널 테마 하나로 추가하고, `text_tokens_meet_wcag_aa_on_every_surface` 목록에 넣어 대비를 고정한다.
- `ui::palette(cx)`는 `ui::apply`가 고른 팔레트를 전역으로 들고 있다가 돌려준다(렌더마다 설정을 복제하지 않는다). `ui::palette_for(mode)`는 모드 기본 팔레트(`MIDNIGHT`·`LIGHT`)만 돌려주므로 화면 코드는 `ui::palette(cx)`를 쓴다.
- 앱 테마 키가 없으면 새 기본값을 쓰고, 명시적으로 저장된 기존 앱·터미널 선택은 유지한다. 터미널 테마 키가 없으면 선택된 앱 테마의 짝을 쓴다.
- 앱 테마를 바꿀 때 그 모드의 터미널 테마가 이전 앱 테마의 짝이면 새 짝으로 함께 바꾸고, 사용자가 다른 터미널 테마를 골라 두었으면 그대로 두고 행에 `맞추기` 버튼을 보인다(`Settings::set_ui_theme_dark`·`set_ui_theme_light`·`match_terminal_theme`).

---

## 4. 타이포그래피 (Typography)

- **기본 UI 글꼴 (`FONT_UI`)**: `".SystemUIFont"` (`gpui-component`가 macOS에서 SF Pro `.AppleSystemUIFont`로 해석). 사이드바·탭 바·패널·대화상자·상태 바·설정 창 등 모든 UI 크롬에 사용한다.
- **고정폭 글꼴 (`FONT_MONO`)**: `"Menlo"`. 터미널 격자, 코드 에디터, 파일 경로, SHA 해시, 단축키 키캡(`ui::keycap`), 수치 배지에만 사용한다.
- **글자 크기 단계 (Type Scale)**: 창의 `rem_size`(16px × UI 줌 배율)를 따라 비례 확대/축소되도록 반드시 아래 `Rems` 상수를 사용한다. UI 크롬에서 임의 픽셀 크기(`.text_size(px(..))`)를 직접 쓰지 않는다.

| 상수 | 기준 크기 (줌 100%) | Orca 대응 | 용도 |
|---|---|---|---|
| `TEXT_3XS` | `10px` (`0.625rem`) | `text-3xs` | 배지·미세 캡션 별칭(`TEXT_2XS`와 동일 크기) |
| `TEXT_2XS` | `10px` (`0.625rem`) | `text-3xs` / `text-[10px]` | 배지, 카운터(`+N`), 미세 캡션, SHA 해시, 상태 알약, 사이드바 서브에이전트 줄 |
| `TEXT_XS` | `11px` (`0.6875rem`) | `text-2xs` / `text-[11px]` | 사이드바 섹션 머리글, 사이드바 세션 행(Orca 에이전트 행 `text-[11px]`), 폼 설명문(`muted_foreground`), 키캡, 상태 바 |
| `TEXT_SM` | `12px` (`0.75rem`) | `text-xs` / `12px` | 설정 행 제목, 탭 라벨, 파일 경로, 부가 텍스트, 기본 고정폭 크기, 사이드바 워크트리 카드 제목 |
| `TEXT_DETAIL` | `12.5px` (`0.78125rem`) | `text-[12.5px]` | 대화·상세 보조 메타데이터 |
| `TEXT_MD` | `13px` (`0.8125rem`) | `13px` | 사이드바 프로젝트 머리줄, 밀도 높은 목록 행, 앱 기본 글자 크기(`theme.font_size`) |
| `TEXT_LG` | `14px` (`0.875rem`) | `text-sm` / `14px` | 모달 대화상자 제목, 온보딩·관리자 페이지 주요 제목 |
| `TEXT_HEADING` | `15px` (`0.9375rem`) | `text-[15px]` | 봇 항목 상세 제목·모달 부제목 |
| `TEXT_XL` | `18px` (`1.125rem`) | `text-lg` | Orca식 생성 대화상자 제목(새 봇) |
| `TEXT_2XL` | `24px` (`1.5rem`) | `text-2xl` | 대화상자의 주인공 입력(새 봇 이름) |

- **봇 아바타 배경 (`BOT_AVATAR_BACKGROUNDS`, `bot_avatar_background`)**: Orca 새 봇의 배경 견본 11색이다. 테마 팔레트가 아니라 봇에 저장되는 사용자 데이터라 두 테마에서 같은 색으로 그린다. 마스코트 SVG의 배경 사각형만 이 색으로 바꾸고, 어두운 색(Graphite·Ink)이면 캐릭터 외곽선 레이어를 켠다.

---

## 5. 간격·모서리 반경·창 크롬·입체감 (Spacing, Radius, Chrome & Elevation)

### 5.1 간격 (`SPACE_*`, 4px 격자)

- `SPACE_1` = `4px`, `SPACE_2` = `8px`, `SPACE_3` = `12px`, `SPACE_4` = `16px`.

### 5.2 모서리 반경 (`RADIUS_*`, Orca `--radius: 10px` 기준)

| 상수 | 값 | 용도 |
|---|---|---|
| `RADIUS_XS` | `4px` | 단축키 키캡(`ui::keycap`), 상태 요약 칩, 인라인 코드 상자, Jump 팔레트 행 |
| `RADIUS_SM` | `6px` | 기본 버튼, 입력칸(`theme.radius`), 워크스페이스 세션·파일 카드 외곽, 인라인 오류 배너(`ui::error_banner`), 드래그 탭 프리뷰 |
| `PANE_CARD_INNER_RADIUS` | `5px` | 1px 테두리를 가진 워크스페이스 카드(`RADIUS_SM`) 모서리에 맞닿는 안쪽 불투명 표면 반경 |
| `RADIUS_MD` | `8px` | 설정 카드·행(`ui::card`, `ui::row`) |
| `RADIUS_LG` | `10px` | 중앙 모달 대화상자(`worktree::Dialog`), Jump 팔레트 외곽(`theme.radius_lg`) |
| `RADIUS_XL` | `14px` | 대형 히어로/온보딩 카드 표면 |
| `rounded_full()` | `9999px` | 상태 점(`STATE_DOT`, `unread_dot`), 상태 알약 배지(`ui::badge`) |

### 5.3 창 크롬 및 레이아웃 정본 치수

- **상단 타이틀바 / 탭 바**: `TITLEBAR_HEIGHT = 36px`, `TAB_BAR_HEIGHT = 36px` (1단 통합 상단 바).
- **macOS 신호등 여백**: `TRAFFIC_LIGHT_INSET = (12px, 10px)`, 신호등 우측 첫 컨트롤 여백 `TRAFFIC_LIGHT_PAD = 78px` (이 영역 안에는 클릭 타깃을 두지 않는다).
- **탭 규칙**: `TAB_MAX_WIDTH = 220px`, `TAB_MIN_WIDTH = 120px`, 탭 안쪽 왼쪽 여백 `SPACE_3`(12px)·아이콘-제목 간격 `SPACE_2`(8px)·닫기 버튼은 오른쪽 끝, 비활성 탭 사이 1px×16px 구분선(`border`, 활성 탭 양옆은 활성 탭 테두리가 대신한다), 비활성 탭 아이콘·상태 점 투명도 `TAB_INACTIVE_OPACITY = 0.7`, 상태 점 지름 `STATE_DOT = 6px`.
- **사이드바·패널·상태바**:
  - `SIDEBAR_DEFAULT_WIDTH = 240pt`, `SIDEBAR_HEADER_HEIGHT = 32px`, `SIDEBAR_EMPTY_PY = 24px`
  - `SIDEBAR_ROW_HEIGHT = 32px` (사이드바 세션 행), `PANEL_ROW_HEIGHT = 26px` (우측 패널 파일·검색 행), `PANEL_TAB_HEIGHT = 24px` (우측 패널 탭), `PANE_HEADER_HEIGHT = 26px` (분할 창 헤더)
  - `PANEL_DEFAULT_WIDTH = 280pt`, `STATUS_BAR_HEIGHT = 20px`, `DIVIDER_HIT_PX = 5pt` (사이드바·우측 패널 열 구분선의 시각적 선은 1pt)
  - **워크스페이스 카드 무대와 포커스 링**: 메인 창에 열린 탭이 있을 때 중앙 `"terminal-surface"`는 `ui::workspace_surface_alpha(p, opacity_pct)`(`p.sidebar` 기반)를 깔고 사방에 `PANE_GAP = 6px` 바깥 여백을 둔다. 보이는 각 세션·파일 칸은 `RADIUS_SM`(`6px`) 모서리와 1px 테두리를 가진 카드로 감싸며, 칸이 둘 이상으로 분할돼 있을 때 현재 활성 창에서 방해 오버레이 없이 실제 키보드 입력을 받는 칸만 `p.ring` 1px 테두리를 그리고(칸이 하나면 포커스는 터미널 커서의 채움·빈 칸이 보여 주므로 `p.border`만 그린다) 나머지 칸(크롬/모달/비활성 창에 의해 보류된 선택 칸 및 비선택 분할 형제 칸)은 `p.border` 1px 테두리를 그린다. 카드 안쪽 모서리에 닿는 불투명 자식 표면은 `PANE_CARD_INNER_RADIUS = 5px`로 맞춘다. 탭이 없는 빈 작업 공간과 `FLOATING_SIZE` 팝아웃 창은 여백과 카드 테두리 없이 꽉 채워 그린다.
  - **분할 칸 사이 리사이즈 거터**: 분할된 카드 사이 간격은 `PANE_GAP = 6px`이며 평소에는 투명하게 비워 무대 배경이 그대로 드러나게 한다. 마우스를 올리면 중앙에 `SPLIT_GUTTER_PILL_THICKNESS = 2px` x `SPLIT_GUTTER_PILL_LENGTH = 24px` 둥근 알약 핸들(`p.split_divider`)을 보이고, 드래그 중에는 `p.split_divider_strong`으로 강조하며, 더블클릭하면 분할 비율을 `0.5`로 되돌린다.
  - 하단 바 버튼은 `STATUS_BAR_BUTTON_HEIGHT = 18px`로 맞춰 터미널 영역을 넓힌다.
  - 상태바 오른쪽 카운터는 0이 아니거나 이상할 때만 보인다: 확인 필요 종·포트·SSH는 1 이상, 데몬 점은 연결 정상(`Link::Up`)이 아닐 때만, 오케스트레이션은 실행·작업이 없으면 숫자 없이 아이콘만 둔다. 세션 수는 늘 보인다.
  - 타이틀바 오른쪽에는 새 탭(`+`·에이전트 선택 ⌄)·검색·더보기(⋯, `titlebar-more`)·오른쪽 패널 토글(`toggle-panel`)을 둔다. 채팅 보기 전환·상하 분할·오른쪽 패널·저장 명령·맥락 복사는 더보기 메뉴 항목이다.
  - 화면 분할 버튼(`pane-split-right`)은 각 활성 세션 칸 우측 상단의 크롬리스 플로팅 헤더 안에 두며(호버 시 `pane-split-down` 및 분할·원격·줌 제어 표시), 채팅 오버레이와 파일 칸 헤더에도 분할 버튼을 둔다.
  - 상태바 계정 팝오버는 본문만 스크롤하며 `STATUS_PROVIDER_BODY_MAX_HEIGHT = 320px`로 상한을 둔다. 짧은 내용은 자연 높이를 쓰고, 탭 사이에는 상한을 적용한 높이를 예약한다. 로컬 계정 목록과 상세는 각각 스크롤하며 선택이 바뀌면 상세를 맨 위부터 보여 준다. 작은 창에서는 상태바·여백과 헤더/하단 메뉴 예산 `STATUS_PROVIDER_CHROME_RESERVE = 16rem`(UI 줌 반영)을 먼저 빼 본문을 줄인다.
  - 상태바 사용량은 `STATUS_USAGE_CONTROLS_WIDTH = 480px`를 컨트롤에 예약하고, 프로바이더당 `STATUS_USAGE_PROVIDER_WIDTH = 280px` 여유가 있으면 두 사용량 창을 `0% 1h 31m · 92% 1d 19h`처럼 표시한다. 상태바의 창 이름·리셋 안내 문장 없이 `%`와 남은 시간(`m`·`h`·`d`)만 쓰며 앱 언어와 무관하다. UI 줌도 반영하며, 좁으면 최대 사용률 창의 `% + 남은 시간`으로 축약한다. 만료된 창은 이전 사용률을 재사용하지 않고 `— now`, 시각을 모르면 퍼센트만 표시한다.
  - 사이드바 상단(헤더 바로 아래)에 검색·아티팩트·에이전트 대시보드(작업 중·완료 개수)·Krill 모바일 진입 행을 라벨이 있는 전체 폭 행으로 둔다. 그 아래가 프로젝트 목록이다.
  - 프로젝트 기준 보기에서는 Orca처럼 프로젝트(저장소·폴더) 행을 호스트별로 분리해 끊지 않고 이어 배치한다. 로컬 프로젝트는 기기명을 표시하지 않으며, 원격(페어링·SSH) 프로젝트는 프로젝트명 우측 같은 줄에 `Server` 아이콘과 기기명(`TEXT_SM`, `muted_foreground`, 최대 폭 50% 말줄임)을 인라인으로 보이고 행 전체에 `프로젝트명 — 기기명` 툴팁을 제공한다. 호버 액션(`+`, 접기 화살표)은 행 우측 `absolute` 오버레이로 띄워 유휴 폭을 확보하고, 하위 워크트리 카드와 폴더 소속 세션에서는 중복 호스트 배지를 생략한다(상태별·묶음 없음 보기와 작업 폴더 없는 세션 묶음에서는 유지). 프로젝트가 없는 연결 호스트와 작업 폴더 없는 세션 묶음은 모든 프로젝트 뒤에 둔다. 연결 안 됐고 프로젝트·세션도 없는 호스트는 목록에 띄우지 않는다(호스트 관리는 설정). 같은 저장소의 연결 워크트리는 형제 행이며 명시적으로 저장한 부모 관계만 중첩한다(모바일 목록도 같다).
  - 사이드바 들여쓰기: 호스트 아래 프로젝트 8px, 프로젝트 아래 카드 12px. 루트 행의 상태 칸은 그대로 두고, 하위 세션 상태 글리프는 부모 카드 상태 칸에서 한 단계(12px) 들여써 계층을 보인다. 호스트·워크트리 계보 여백은 한 번만 적용하고 계보 깊이는 유지한다. 상세·컴팩트 카드와 대량 목록은 같은 가상화 경로와 들여쓰기를 쓴다.
  - 상태 요약 아이콘: `STATUS_GROUP_ICON = 15px`, 아이콘 사이 간격 `STATUS_GROUP_GAP = 2px` (`ui::status::summary_element` 전용)
- **오버레이·보조 창·설정 레이아웃**:
  - 중앙 모달 대화상자 너비: `DIALOG_WIDTH = 512px` (창 폭이 좁으면 양옆 16px 여백 유지), 설정 내 넓은 모달 너비 `SETTINGS_MODAL_WIDTH = 640px`
  - 메인 사이드바와 본문 페이지가 함께 있을 때는 본문에 최소 창 폭(`MIN_WINDOW_WIDTH`)을 남길 수 없는 창에서 메인 사이드바를 임시로 숨긴다. 저장한 너비·접힘 선호는 유지하고 창을 넓히면 복원한다.
  - 큰 모달 크기는 `ui::page_modal_size`(폭 680~1080, 높이 480~760, 창 가장자리 8px 유지) 하나로 계산한다.
  - 설정 화면 좌측 탐색 열 너비: 모달 폭 `60rem` 이상 `SETTINGS_NAV_WIDTH = 248px`, 그 아래 `SETTINGS_NAV_WIDTH_NARROW = 10.5rem`(줌 100%에서 168px). 우측 본문 열 최대 너비 `SETTINGS_CONTENT_MAX_WIDTH = 1120px` (별도 창에서 초대형 모니터의 과도한 행 길이 방지). 제목 띠는 두지 않는다. "설정"은 탐색 열 위, 탭 이름과 닫기는 본문 위 머리 띠(`SETTINGS_BAND_HEIGHT = 44px`, 좁으면 `SETTINGS_BAND_HEIGHT_NARROW = 40px`)에 두고, 하위 페이지는 머리 띠 앞에 부모로 돌아가는 버튼을 붙인다. 부제는 본문 첫 줄이다. 모달 폭이 `42.5rem` 미만(줌 100%에서 680px)이면 탐색 열 대신 탭 선택 드롭다운과 검색을 머리 띠 아래에 표시하고 본문 좌우 여백을 `SPACE_4`로 줄인다. 기준이 rem이라 UI 줌을 높이면 그만큼 일찍 좁아진다.
  - 설정 검색: 입력하는 순간 본문이 맞은 설정 목록으로 바뀌고 탭 본문은 만들지 않는다. 탐색 열 탭은 자리를 지키며 맞은 개수를 붙이거나 흐려진다. ↑↓로 고르고 Enter나 클릭으로 그 행까지 간 뒤 검색어를 비운다. Esc는 검색어를 지우고, 비어 있으면 설정을 닫는다.
  - 채팅 대화와 입력창은 `CHAT_CONTENT_MAX_WIDTH = 46rem`(줌 100%에서 736px)의 같은 중앙 열에 정렬한다. 좁은 칸에서는 가용 폭을 채우며 가로로 넘치지 않는다(Orca `--chat-content-max-width`).
  - 토글 스위치(`ui::switch`) 치수: 트랙 `SWITCH_WIDTH = 32px` × `SWITCH_HEIGHT = 18px`, 썸 지름 `SWITCH_THUMB = 14px` (콤팩트 `ui::switch_compact`: `SWITCH_COMPACT_WIDTH = 24px` × `SWITCH_COMPACT_HEIGHT = 14px`, 썸 `SWITCH_COMPACT_THUMB = 10px`)
  - 상단 커맨드/Jump 팔레트 너비: `COMMAND_PALETTE_WIDTH = 900px`
  - 세션 기록은 우측 패널의 탭으로 열며 `PANEL_DEFAULT_WIDTH`와 사용자가 조절한 패널 폭을 따른다. 목록은 남은 높이 전체를 스크롤 영역으로 사용하고, 바깥 클릭으로 닫지 않는다.
  - 팝아웃 기본 크기: `FLOATING_SIZE = 640×400`. 인앱 대시보드는 창 가장자리 16px 여백 안에서 `DASHBOARD_SIZE = 1800×1100`까지 확장한다. 레인은 `DASHBOARD_LANE_MIN_WIDTH = 240px` 이상을 유지하고, 좁은 창에서는 가로로 스크롤하며 각 레인의 카드는 세로로 스크롤한다.

### 5.4 입체감과 그림자 (Elevation & Shadows)

Orca와 동일하게 그림자는 꼭 필요한 곳에만 3단계로 제한한다. 4번째 단계를 발명하지 않는다.

1. **Inset hairline (기본)**: `border_1()` + `border_color(p.border)`. 거의 모든 카드·패널·구분선이 이 단계에 놓인다.
2. **Subtle lift**: `bg(p.card)` + `border_1()` + `border_color(p.border)` (`ui::card`). 캔버스 위에 얹힌 설정 행·그룹 카드.
3. **Floating**: `bg(p.popover)` + `border_1()` + `border_color(p.border)` + `.shadow_lg()`. 편집기/터미널 표면을 벗어나는 팝오버, 드롭다운, Jump 팔레트, 그리고 `MODAL_BACKDROP`(`ui::modal_backdrop`) 위에 뜨는 중앙 모달 대화상자에만 사용한다. `.shadow_lg()` 외의 그림자 단계(`.shadow_xs()` / `.shadow_sm()` / `.shadow_md()` / `.shadow_xl()` / `.shadow_2xl()`)는 쓰지 않는다.

---

## 6. 컴포넌트 및 프리미티브 (`crate::ui` & `gpui-component`)

### 6.1 버튼 변형 우선순위 (`gpui_component::button::Button`)

| 변형 | 메서드 | 용도 |
|---|---|---|
| **Primary** | `ui::primary(id, label)` (`.small().primary()`) | 한 화면/대화상자 흐름 또는 카드 헤더의 대표 일괄 액션(생성, 저장, 승인, 전체 설치, 모두 자동 설정). 세그먼트 활성 항목에는 쓰지 않는다(아래 §6.3) |
| **Outline / Secondary** | `ui::secondary(id, label)` (`.small().outline()`) | 주 동작 옆의 보조 동작, 개별 행 액션(스킬 설치, 연결 테스트, 폴더 열기, 가져오기, 복사) 등 채움 버튼이 무거울 때 |
| **Ghost** | `ui::ghost(id, label)` (`.small().ghost()`) | 아이콘 전용 툴바 버튼, 목록 행 부가 액션(초기화·해제), **취소(Cancel)·닫기(Close)·건너뛰기(Skip)** |
| **Danger** | `.danger()` / `ui::danger_confirm(...)` | 삭제, 기록 지우기, 신뢰되지 않은 스크립트 강제 실행 등 되돌릴 수 없는 파괴적 동작. **절대 취소/닫기에 쓰지 않는다.** |

- 버튼 크기는 주변 행 높이에 맞춘다(24~28px 툴바·상태바에는 `.xsmall()`, 설정 행에는 `.small()`, 모달 하단 주 동작에는 기본 크기).

### 6.2 화면 전환 및 오버레이 선택 기준 (Picking the Right Surface)

| 원하는 UX | 선택할 패턴 | 쓰면 안 되는 것 |
|---|---|---|
| **설정·모바일·아티팩트·자동화** | **창 중앙 큰 모달 (`ui::modal_backdrop`)**: 메인 `Shell` 창의 터미널 화면 위에 띄우고 `Esc`·바깥 클릭으로 닫는다. 한 번에 하나만 열린다 | 터미널 영역을 페이지로 바꾸기, 별도 OS 새 창(`cx.open_window`) 띄우기(설정 창은 메인 창이 없을 때의 대체 경로로만 남긴다) |
| **집중 입력·결정이 필요한 짧은 생성 흐름** (새 워크트리 `worktree::Dialog`) | **창 중앙 모달 (`ui::modal_backdrop` + `DIALOG_WIDTH`)**: `MODAL_BACKDROP` 스크림, `Esc`·바깥 클릭 닫기 | 사이드바 안에 좁게 인라인으로 구겨 넣기 |
| **빠른 퍼지 검색·세션 이동 (`jump::Palette`)** | **상단 플로팅 팔레트 (`COMMAND_PALETTE_WIDTH`)**: 상단 80px 오프셋, `Up`/`Down`/`Enter`/`Escape` 캡처 | 전체 화면 모달 |
| **클릭/우클릭 액션 메뉴** | `gpui_component::menu::{PopupMenu, DropdownMenu, ContextMenuExt}` | 수제 팝오버 목록 |
| **아이콘 전용 버튼·축약 배지의 이름 설명** | `.tooltip(...)` | 본문에 꼭 필요한 경고나 상호작용 컨트롤을 툴팁에 숨기기 |
| **지속적인 인라인 상태 표시** | 인라인 텍스트 + `ui::badge(p, tone, text)` | 사라지는 알림 |

### 6.3 폼 및 설정 행 해부도 (`crate::ui::primitives`)

설정 탭과 폼 화면은 [`ui/primitives.rs`](../crates/krill-ui/src/ui/primitives.rs)의 2열 문법을 표준으로 삼는다.

- **섹션 머리글**: `ui::section_title(p, id, title)` — `TEXT_SM` + `SEMIBOLD` + `p.muted_foreground` + 하단 1px 구분선.
- **2열 설정 행**: `ui::row(p)` 안에 왼쪽 `ui::label(p, title, desc)`과 오른쪽 `ui::controls()`를 배치한다.
  - 좁은 폭에서는 행·컨트롤·세그먼트 트랙을 줄바꿈하고 컨트롤 묶음 폭을 부모 안으로 제한한다. 설정 전용 `settings::layout::label`은 행의 절반을 기준 폭으로 선호해 컨트롤 때문에 라벨이 0폭으로 무너지기 전에 다음 줄로 보낸다. 높이가 자동인 세로 카드에서는 상대 기준 폭이 자연 콘텐츠 높이로 해석된다. 공용 `ui::label`에 고정 픽셀 `flex_basis`를 넣지 않는다. 세로로 쌓는 카드는 `ui::card`에 `flex_col`을 적용한다. 줄바꿈하는 가로 행인 `ui::row`의 방향만 세로로 바꾸면 자식이 새 열로 밀릴 수 있으므로 사용하지 않는다.
  - **불변식**: `ui::card`와 `ui::row`는 항상 `w_full().min_w_0()`을 가져 부모 열을 채우면서 내부 긴 텍스트·자식 요소 때문에 부모 폭 밖으로 넘치지 않게 한다. `ui::label`은 반드시 `flex_1().min_w_0()`을 갖고, 오른쪽 컨트롤 묶음(`ui::controls`)은 `flex_none()`을 갖는다. `justify_between` 행 안에서 `flex_1()` 없이 `min_w_0()`만 주면 gpui flex 레이아웃에서 텍스트 열 폭이 0px로 무너져 한 글자씩 세로 줄바꿈되는 결함이 발생하며(OWE-651), 반대로 `flex_1().min_w_0()` 없이 긴 설명문을 넣으면 우측 버튼이 카드 테두리 밖으로 밀려 나간다(OWE-793).
- **업데이트 페이지**: 앱 버전 행과 릴리스별 변경 사항을 카드 없이 하단 1px 구분선만 있는 행으로 그린다(`settings/updates.rs`). 변경 사항은 줄글 목록이며 받는 동안 문구를 띄우지 않는다(§7.0).
- **묶음 행**: `ui::group(p, rows)` 안에 `ui::group_row()`를 넣는다. 한 장의 카드에 행을 잇고 사이 구분선은 `ui::group`이 그린다. 행 안 문법은 2열 설정 행과 같다(`layout::label` + `ui::controls`).
- **테마 견본**: `ui::theme_swatch`는 테마의 실제 팔레트와 짝 터미널 ANSI 색으로 축소판을 그린다. 높이 52px, 색 칩은 8px 이상, 고른 칸은 `ring` 2px과 체크로 표시한다. 모달 폭에 따라 3, 5, 7열이다(`SettingsFrame::theme_columns`). 메뉴 없이 누르면 바로 적용한다.
- **불리언 토글 스위치**: `ui::switch(p, id, checked, disabled, on_toggle)` — 켜기/끄기 불리언 설정은 2버튼 나열 대신 단일 알약 트랙(`SWITCH_WIDTH` × `SWITCH_HEIGHT`)과 원형 썸(`SWITCH_THUMB`) 스위치로 일관되게 표현한다.
- **세그먼트 컨트롤**: `ui::segmented_control(p, items)` + `ui::segment(id, label, active)` — 2~4개 선택지(테마·언어·커서 모양·캐시 TTL·임계값 프리셋 등)는 개별 버튼으로 흩어 놓지 않고 테두리 있는 트랙 안에 묶는다. Orca `SettingsSegmentedControl`과 같게 트랙은 `background` 50% + `border` + `RADIUS_SM`, 활성 항목은 `accent` 바탕 + `accent_foreground` + `MEDIUM`, 비활성 항목은 바탕 없이 `muted_foreground` 글자다. 활성 항목을 `primary`(다크 모드 흰 채움)로 그리면 같은 화면의 주 동작 버튼과 무게가 겹치므로 금지한다. 선택지 라벨에 영어 괄호 병기(`끄기 (Off)`)를 붙이지 않는다.
- **모달 입력 필드 라벨**: `ui::field_label(name, optional_suffix, p)` — `<Input>` 바로 위에 `gap_1`로 쌓는다.
- **인라인 오류 배너**: `ui::error_banner(p, message)` — 모달이나 폼 안에서 실패 사유를 사용자가 읽고 재시도할 수 있게 고정 표시한다.
- **단축키 칩**: `ui::keycap(p, keys)` — 단축키 표시가 필요한 곳에서는 개별 스타일을 만들지 않고 반드시 `ui::keycap`을 쓴다. 실제 플랫폼 바인딩(`⌘`, `⇧`, `⌥`, `⌃`)과 표기가 정확히 일치해야 한다.

### 6.4 아이콘 및 에이전트 상태 인디케이터 (`ui::icons`, `ui::status`)

- **브랜드 아이콘 (`ui::icons`)**: Claude, Codex(OpenAI), Antigravity, OpenCode, Cursor, Pi는 Orca에서 쓰는 자산을 [`ui/icons/orca/`](../crates/krill-ui/src/ui/icons/orca/)에 번들한다. Orca의 글리프 경로·색·여백·비율과 PNG 원본을 보존하며 런타임 네트워크 요청은 하지 않는다. Krill 코랄 로고는 `ui::icons::krill_brand_icon`을 사용한다.
- **Krill 브랜드 마크 (`ui::icons::krill_brand_icon(size_px, p)`, `ui::icons::brand_mark_tile(size_px)`)**:
  - 마크는 코랄 크릴 하나로 통일한다(데스크톱·메뉴 막대 모노·모바일·웹). 사용처: 사이드바 헤더("Krill" 앞, `ICON_MD`), 빈 작업 공간 히어로(`brand_mark_tile`, 남색 `#08090e` 둥근 상자 `RADIUS_LG` 안 코랄 마크), 메뉴 막대(모노 크릴), 모바일 PWA·웹 랜딩(같은 크릴 SVG).
  - 색: 다크 바탕 `KRILL_CORAL` `#ff5238`, 라이트 바탕 `KRILL_CORAL_LIGHT` `#d63a24`(흰 바탕 4.68:1; `#ff5238`은 3.09:1). `krill_brand_icon`이 팔레트 바탕에 맞춰 고르고(`ui::icons::krill_coral(p)`), `brand_mark_tile`은 바탕이 늘 남색이라 `#ff5238`을 쓴다.
  - **코랄 규칙**: 코랄은 Krill 자신(브랜드 마크)에만 쓴다. 상태 의미(오류·경고·작업 중)에 쓰지 않는다 — `destructive`·탭 Red와 색상각이 9~13°밖에 차이 나지 않아 색약 사용자가 혼동한다. 버튼 채움·포커스 링·선택 배경에도 쓰지 않는다. 예외는 터미널 `Krill Deep` 커서 하나다.
- **UI 아이콘**: `gpui-component`의 Lucide 아이콘(`IconName`)과 `ui/icons.rs`의 Lucide SVG 상수를 사용한다. 다른 아이콘 세트를 섞지 않는다.
- **상태 글리프 (`ui::status::status_glyph`)**:
  - 모든 작업 중(`Working`) 스피너는 `Animation::repeat_synced()`(1초 30fps 연속 회전)를 공유해 탭과 사이드바 전체에서 같은 위상으로 회전하며, 창이 비활성화되면 0fps 정적 링으로 멈춰 GPU·배터리 부하를 없앤다.
  - 작업 중 스피너 모양은 Orca 3/4 링 대신 **테이퍼드 코멧 링**(은은한 배경 트랙 + 연속 알파 꼬리 + 둥근 선두, `RING_SVG`)이다.
  - **채팅 칸에서는 진행 중인 턴 하나에 스피너도 하나다.** 턴 머리글(아바타·스피너·경과 시간·지금 하는 일)만 돌고, 머리글이 화면 밖이면 입력창 위 상태 줄이 스피너를 넘겨받는다. 그 아래의 작업 기록·생각 과정·워커 목록·전송 버튼, 그리고 옆 작업실의 머리말과 열려 있는 채팅 줄은 정적 아이콘이나 멈춘 점(`ui::status::still_status_glyph`)으로 그리고 같은 상태를 글로 되풀이하지 않는다. 답을 기다리는 턴은 스피너 대신 `agent_question` 점과 "응답 대기"를 쓴다.
  - **접근성 감속(`cx.reduce_motion()`)**: 움직임 감속이 켜져 있으면 멈춘 코멧 꼬리가 고장처럼 보이지 않도록 닫힌 정적 링(`RING_FULL_SVG`, 0fps)으로 대체한다.
- **워크트리 상태 요약 (`ui::status::summary_element`)**: 주의를 요하는 순서(`Waiting` → `Blocked` → `Working` → `Done` → `Exited` → `Unknown`)로 최대 3개 그룹(`MAX_GROUPS`), 그룹당 최대 3개 에이전트 아이콘(`MAX_GROUP_ICONS`)을 간격을 두고 나란히 그리고 나머지는 `+N`으로 축약한다. 세션 목록을 펼치면 요약 바는 세션 개수와 접기 화살표로 바뀐다. 접힘·펼침 모두 요약 바와 그룹에 별도 배경·테두리를 두지 않는다(알약 없음). 행 호버·선택과 활성 워크트리 표면(`worktree_sidebar` 배경 + `worktree_sidebar_border` 1px)은 유지한다.
- **사이드바 카드 배지**: `기본` 표시와 배지 줄(체크포인트·호스트·이슈·포트)은 배경·테두리 없는 `TEXT_XS` `muted_foreground` 글자다(포트만 `success`). 세션 행은 상태 글리프·에이전트 아이콘·제목·경과 시간만 상시 보이고, 계정 라벨이 없는 계정 전환 버튼은 행 호버 때만 보인다.

### 6.5 프로바이더 아이콘 (Provider & Agent Icons — OWE-875)

프로바이더(`ProviderKind`: Claude, Codex, Antigravity, OpenCode)나 에이전트(`claude`, `codex`, `agy` / `antigravity`, `opencode`, `cursor` / `cursor-agent`, `pi`, 커스텀 에이전트)가 표기되는 모든 화면 지점은 [`ui/icons.rs`](../crates/krill-ui/src/ui/icons.rs)의 공용 브랜드 아이콘 헬퍼와 **토큰화된 아이콘 크기(`ICON_*`)**를 사용한다. Codex·OpenCode·Pi의 단색 글리프는 Orca처럼 주변 텍스트의 전경색을 따른다. `ProviderKind::Gemini`는 제거된 wire tombstone(계정·사용량 화면에 미표시)이라 빈 박스로 두고, 미분류·제거된 에이전트 ID는 앰버 문자 폴백으로 그린다. 에이전트 ID·전경 프로세스 이름·제목의 독립된 `pi`/`π` 표기를 공용 `ui::status`에서 식별한다.

1. **Orca 자산 및 테마 처리**:
   - 자산은 Orca의 `components/status-bar/icons.tsx`, `lib/agent-icon-glyphs.tsx`, `src/shared/agent-icons/`에서 가져와 [`ui/icons/orca/`](../crates/krill-ui/src/ui/icons/orca/)에 보관한다. [`sources.json`](../crates/krill-ui/src/ui/icons/orca/sources.json)에 원본 리비전·경로·변환 내용·SHA-256을 기록하고 MIT 라이선스를 함께 보존한다.
   - **Claude**는 Orca의 Clay 스파크, **Codex (OpenAI)**는 24×24 블로섬 글리프, **OpenCode**는 내부 블록 투명도 0.28을 포함한 글리프, **Pi**는 단색 π 글리프를 쓴다. JSX를 SVG로 옮길 때 경로·fill·viewBox를 그대로 유지한다.
   - Codex·OpenCode·Pi는 `currentColor`를 테마·선택·비활성 전경색에 맞춰 그린다. Claude는 `#D97757`을 유지한다. **Antigravity·Cursor**는 Orca의 PNG 원본을 RGB 이미지로 그린다. 경로를 다시 그리거나 별도 하이라이트를 합성하지 않는다.
   - SVG의 viewBox·내부 여백·가로세로비와 PNG 비율을 유지한다. 토큰 크기의 상자 안에 맞추고, 꽉 채우려고 자르거나 늘이지 않는다.
   - **커스텀 / 미분류 에이전트**만 `CUSTOM_AGENT_COLOR` (`#F59E0B`, 일반 요소는 앰버 문자, 메뉴는 중립 봇 `CUSTOM_AGENT_SVG`) 폴백을 쓴다.
2. **아이콘 크기 토큰 (`crate::ui::ICON_*`)**:
   - `ICON_XS` (`12px`): 고밀도 인라인 배지 — 사이드바 세션 행(`session_row`), 관리자 계정 행 프로바이더 배지, AI Vault / Jump 에이전트 필터 칩
   - `ICON_SM` (`13px`): 기본 행·탭 아이콘 — 상단 탭 바 탭, 워크트리 카드 하단 에이전트 알약 및 요약 칩(`summary_element`), 다른 계정으로 이어가기 모달, Jump 팔레트 세션/Vault 행, AI Vault 검색 결과 행, 온보딩 점검 행(`agent.*`, `hook.*`)
   - `ICON_MD` (`14px`): 카드·팝오버 헤더 — 상태바 프로바이더 사용량 팝오버 헤더, 탭 드래그 프리뷰, 최근 탭 전환기(`Ctrl+Tab`), 에이전트 대시보드 카드, 예약 실행(Schedules) 카드, 메뉴/드롭다운 항목(`provider_menu_icon`, `agent_menu_icon`)
   - `ICON_LG` (`16px`): 섹션 머리글 — 관리자 > 계정(`Accounts`) 프로바이더 섹션 헤더
   - `ICON_XL` (`18px`): 프로필 아바타 — 관리자 > 에이전트(`Agents`) 프로필 카드(32×32px 타일 내부)
3. **렌더링 헬퍼 선택 및 텍스트 병기 원칙**:
   - 일반 `div` 자식에는 공용 Orca 자산을 그리는 `ui::icons::provider_icon(provider, size_px, fallback)` / `ui::icons::agent_brand_icon(agent_id, size_px, fallback)`을 사용한다.
   - 버튼·메뉴도 동일한 Orca 자산을 쓴다. `ui::icons::provider_menu_icon(provider)` / `ui::icons::agent_menu_icon(agent_id)`은 SVG 글리프에는 `Icon::data`, PNG에는 `Icon::image_variants`를 사용하며 `Button::icon`·`PopupMenuItem::icon`·`PopupMenu::submenu_with_icon` 슬롯에 그대로 넣는다.
   - **텍스트 유지/대체 기준**: 탭·사이드바 세션 행·워크트리 요약 알약처럼 세션/워크트리 제목이 함께 표시되는 고밀도 영역은 공식 아이콘만으로 에이전트를 식별하고, 메뉴 항목·설정 섹션 헤더·필터 칩·온보딩 선택지처럼 명확한 이름 식별이나 접근성이 필요한 곳은 `[공식 아이콘 + 텍스트]`를 함께 표기한다.
   - 제3자 상표·아이콘 출처 고지는 [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)(`docs/licensing/generate_notices.py`)에 유지한다.

### 6.6 봇 채팅 카드 (Bot Chat Cards)

봇 채팅은 말과 일을 한 겹의 카드로 나눈다. `#79` 태그나 작업 카드를 누르면 그 항목의 작업실이 열린다. 구현은 `shell/chat/`의 `view`·`feed_marks`·`bot_work`·`decision_card`·`artifact_cards`다.

- **답변 카드**: 답변마다 한 장이다(`chat_composer_surface` 바탕, `chat_composer_border` 1px, `RADIUS_LG`). 받는 중과 끝난 뒤의 모양이 같아 턴이 끝나도 움직이지 않는다. 답변이 다룬 항목은 본문 위에 `#79` 태그로 최대 3개 보이고 나머지는 `+N`으로 줄인다.
- **시간 구분선**: 메시지 사이가 30분 이상 비거나 날짜가 바뀔 때만 가운데에 `TEXT_XS` `muted_foreground` 시각을 넣는다. 질문과 그 답 사이에는 넣지 않는다. 걸린 시간은 턴 막대가 말한다.
- **결정 카드**: 봇이 기다리는 질문을 대화 끝에 하나씩 묻는다(`agent_question` 테두리). 답은 전체 폭 버튼이고 추천만 채운다. 누르면 바로 고른 것으로 보이고, 거절되면 되돌리고 이유를 적는다. 이유가 나타나도 버튼은 움직이지 않는다.
- **작업 카드**: 항목마다 지금 작업의 시작이나 24시간 안의 완료 하나만 카드로 그리고, 다른 변경은 한 줄로 남긴다. 번호·제목·상태·지난 시간을 담고 상태는 멈춘 아이콘으로 그린다(§6.4). 좁은 칸(460px 이하)에서는 상태와 시간이 둘째 줄로 내려간다.
- **산출물 카드**: 답변이 건넨 파일·PR·링크를 답변 아래에 최대 4장 보인다. 사람이 열어 볼 결과물만 카드로 만들고 소스 코드 링크는 본문에 둔다.
- **활성 작업 띠**: 채팅 머리글 아래 한 줄에 결정·실행 중·대기 개수를 보이고, 누르면 작업실의 그 목록을 연다. 0인 상태는 빼고 전부 0이면 띠를 그리지 않는다. 색은 결정(`agent_question`)에만 쓴다.
- **병렬 작업 행(`krill:item:*`)**: 도구 호출이나 새 턴으로 그리지 않는다. 항목이 받은 메시지는 말풍선 아래에, 항목의 답은 답변 위에 작업 카드를 붙인다. 카드가 말한 제목을 본문이 되풀이하지 않는다.
- **메시지 옮기기**: 새 작업이 된 메시지에는 합치기, 작업에 합류한 마지막 메시지에는 분리 버튼을 하나만 둔다(데스크톱은 카드 옆 `ghost`이고 좁은 칸에서는 아이콘과 툴팁, 모바일은 카드 제목 아래 글자 버튼). 누르면 바로 잠기고, 옮겨지면 사라진다. 거절과 구 데몬은 오류가 아니라 안내로 알리고 버튼을 되살린다. 작업 상세에도 같은 이동을 두되 데스크톱은 상태 메뉴, 모바일은 제목 카드 안이다.
- **바로 보내기**: 터미널 없이 도는 봇의 홈에서는 봇이 일하는 중에도 메시지를 데몬에 바로 보내고 대기열 버튼을 두지 않는다. 말풍선은 진행 중인 턴 아래에 남고 자기 행이 나올 때 사라진다. 봇이 2분 넘게 쉬어도 행이 없으면 다시 보내기를 보인다. 다른 채팅은 앱 대기열을 쓴다.
- **모바일(`screens/chat.js`)**: 같은 카드와 규칙을 쓴다. 다른 점은 다섯이다. 시간 구분선은 10분이면 넣고, 작업 카드는 턴마다 항목당 한 장이며, 기다리는 결정은 모두 한꺼번에 보인다. 바로 보내는 홈에서도 봇이 일하는 동안 끼어들기 버튼은 남긴다. 봇이 2분 넘게 쉬어도 행이 없는 말풍선은 다시 보내기를 보이지 않고 지운다.

---

## 7. 필수 UX 원칙 (Mandatory UX Rules)

독립적으로 작업할 때 가장 틀리기 쉬운 규칙들이다. 모든 UI 변경에 예외 없이 적용한다.

### 7.0 즉시 반응 (Instant by Default)

Krill은 Linear처럼 **어떤 동작이든 누르는 순간 끝난 것처럼 보이는** 프로그램이다. 딜레이가 느껴지면 버그로 다룬다.

- **화면 먼저, 응답은 뒤에서**: 칸 분할·탭 열기·화면 전환·목록 변경은 UI 상태를 그 프레임에 바꾸고, 데몬·git·네트워크 응답은 백그라운드에서 채운다(낙관적 갱신). 응답을 기다린 뒤에 화면을 바꾸지 않는다.
- **로딩 문구로 덮지 않는다**: 기다리는 동안은 최종 모양의 빈 자리(빈 터미널 면, 빈 행)를 보인다. "연결 중…" 같은 문구·스피너는 §7.3 시간표대로 1초를 넘길 때만 띄운다(예: 새 칸의 `CONNECTING_GRACE`). 오류는 바로 알린다.
- **기다리는 동안에도 입력을 받는다**: 세션이 붙기 전의 키 입력은 버리지 않고 첫 세션에 보낸다(`Pane::link`).
- **사용자 동작 경로에 무거운 일을 두지 않는다**: 요청-응답 왕복과 UI 스레드에서 git 자식 프로세스·디스크 스캔·불필요한 연결 왕복을 하지 않는다. 미리 계산하거나, 파일만 읽어 정하거나, 백그라운드로 옮긴다(예: 새 세션 환경 변수의 워크트리 판정은 git 없이 `.git`을 읽는다).
- **낙관적 화면도 정직하게**: 결과를 확인하기 전에는 결과 동사를 쓰지 않는다(§7.1). 실패하면 화면을 이전 상태로 되돌리고 이유를 보인다.

### 7.1 미구현 기능 표시 금지 및 문구 과장 금지 (No Unimplemented Chrome or Overclaiming Copy)

- **있는 기능만 표기한다**: Orca의 UI/UX를 참조하더라도 **Krill에 실제로 구현되어 동작하는 기능만 화면에 그린다.** 아직 없는 기능(예: 스킬 마켓, 작업/칸반 보드, 미구현 자동화 탭, 동작하지 않는 플레이스홀더 버튼/단축키 칩)을 껍데기만 복사해 노출하는 것은 엄격히 금지한다. 아티팩트는 기본 활성화되며 사이드바에서 설정 경유 없이 인앱 목록으로 이동한다. 목록은 열기·새로고침·페이지 추가 시에만 조회한다.
- **조건부 노출**: 프로비저닝 설정이 켜져야만 성립하는 '다른 계정으로 이어가기'(`ui::status::continue_chip_visible`)나 데몬 기능 협상(`FEAT_*`)이 필요한 컨트롤은 해당 기능이 실제로 활성화된 상태에서만 노출한다.
- **문구 정직성**: 코드가 실제 상태나 결과 데이터를 확인하기 전에는 "보호됨", "검증됨", "삭제됨", "적용 완료" 같은 결과 동사를 쓰지 않는다. 진행 중일 때는 중립적인 과정 문구를 쓰고, 실제 결과가 도착했을 때만 결과 문구를 표시한다.

### 7.1.1 카피 톤 (Krill Voice)

- **차분하고 사실만**: 감탄·과장·불안을 부르는 말("치명적", "위험!", "완벽하게")을 쓰지 않는다. 지금 무엇이 어떤 상태인지 한 문장으로 말한다.
- **보존·이어짐 어휘**: 세션이 안전한 상황(데몬 재연결 중, 앱 재시작·업데이트, 탭 밖 분리 세션)은 "끊김"·"오류"가 아니라 "보존", "이어짐", "계속 실행 중"으로 말하고 `preserve` 톤으로 그린다. 사용자 조치가 필요한 실패(재연결 실패, 멈춤)만 `warning`·`destructive`를 쓴다.
- **결과 동사 규칙**: "다시 연결했습니다", "세션 {n}개에 다시 연결했습니다" 같은 결과 문구는 실제 결과(세션 목록 도착 등)를 확인한 뒤에만 보인다(§7.1). 확인 전에는 "다시 연결하는 중…"처럼 과정 문구를 쓴다.
- **프로세스 이름은 정확히**: PTY와 세션은 **krill-holder**가 소유하고, **krilld**는 세션 데몬(질의 응답·저장·상태)이다. "세션은 krilld에서 실행됩니다"처럼 쓰지 않는다. 사용자 문구에서는 프로세스 이름을 빼고 "세션은 계속 실행됩니다"로 쓰거나, 구조 설명이 필요할 때만 "세션은 krill-holder가 보관합니다"라고 쓴다.

### 7.2 큰 모달 vs 짧은 모달 대화상자

모달은 `ui::modal_focus_scope`로 Tab/Shift-Tab을 내부에 가두고, 열기·닫기 때 입력 포커스를 옮기고 복구한다. 이 공용 범위는 `gpui_component::Root`가 없는 메인 셸에서도 동작하며 원래 Dialog 역할·이름을 유지한다. `ui::modal_backdrop`은 뒤쪽 화면으로 마우스 클릭이 통과하지 않게 막는다. `ui::switch`는 Switch 역할·토글 상태·포커스 링과 Enter/Space 활성화를 제공하고, 호출부는 현지화된 `aria_label`을 지정한다.

- **설정·모바일·아티팩트·자동화는 큰 모달**: `⌘,`나 사이드바 버튼을 누르면 새 창이나 페이지 전환 없이 메인 창 위에 큰 중앙 모달로 연다. 열려 있는 동안 터미널 입력은 멈추고, `Esc`·바깥 클릭으로 닫으면 터미널로 돌아간다.
- **그 밖의 모달은 짧은 결정·생성에만**: 새 워크트리 생성이나 파괴적 충돌 확인처럼 현재 맥락 위에서 즉시 입력/결정하고 닫는 흐름만 `ui::modal_backdrop` 중앙 모달을 쓴다.

### 7.3 체감 소요 시간에 맞춘 피드백과 공간 사전 예약 (In-Flight Feedback & Pre-Reserved Footprint)

| 소요 시간 | UI 피드백 규칙 |
|---|---|
| `0 ~ 100ms` | 아무 스피너/문구 전환도 보여 주지 않는다(찰나의 깜박임은 글리치로 보인다). |
| `100ms ~ 1s` | 중복 제출 방지를 위해 컨트롤 비활성화(`disabled`)만 즉시 걸어 둔다. |
| `1s ~ 3s` | 비활성화 + 스피너 또는 상태 문구 전환(예: "생성 중…"). 낙관적으로 먼저 바꾼 화면(§7.0)은 이 단계에서만 과정 문구를 덧붙인다. |
| `3s 이상 / 다단계` | 현재 단계 라벨(예: 워크트리 백그라운드 준비 상태 + 취소 버튼)을 표시한다. |

- **공간 사전 예약 (Pre-reserve footprint, 레이아웃 시프트 금지 — CONVENTIONS G7·G8)**: 상태·선택·호버가 바뀔 때 컨트롤이나 컨테이너의 크기가 변해 주변 레이아웃이나 팝오버 위치가 흔들리면 안 된다.
  1. **버튼·배지 상태 전환**: 2단계 삭제 확인 버튼(`ui::danger_confirm`)과 진행 중 문구가 바뀌는 버튼(`ui::button_with_reserved_label(id, 기본 문구, 진행 문구, 진행 여부)`)은 후보 문구들을 같은 1×1 `grid()` 칸에 겹쳐 그리고 비활성 분기에 `Styled::invisible`을 걸어 가장 넓은 폭을 항상 예약한다. 무장·진행 상태에서 옆 버튼("이름 변경" 등) 자리를 침범해 오클릭을 유발하는 사고(OWE-704)를 원천 차단한다.
  2. **마스터-디테일·인라인 탭·호버 상세 고정**: 마우스 호버(`on_mouse_move`), 행 선택, 인라인 세그먼트 탭 전환(예: 상태바 프로바이더 팝오버의 계정 상세·원격 기기 탭), 인라인 2단계 확인(`reset_armed`)으로 내용이 바뀌는 영역은 모든 후보 분기를 1×1 `grid()`(`row_start(1).col_start(1)`)에 겹쳐 비활성 분기를 `invisible()`로 두거나 고정 치수를 예약해, 호버·탭 전환·무장 전후 팝오버와 하단 메뉴 항목의 `bounds`가 1px도 흔들리지 않게 한다(비활성 분기는 레이아웃 측정에만 쓰고 접근성·히트테스트·`debug_selector` 트리에 노출하지 않는다).
  3. **Flex 가로 행 텍스트 열 폭 보장 (1글자 세로 줄바꿈 금지)**: 가로 `flex` 행 안에 고정 폭(`w(..)` + `flex_none()`) 열들과 가변 텍스트 열(`flex_1().min_w_0()`)을 함께 둘 때, 고정 폭 열들의 합이 부모 폭을 다 차지하면 `min_w_0()` 텍스트 열이 `0px`로 붕괴해 글자가 세로(`계\n정`)로 줄바꿈된다. 반드시 가변 열의 잔여 폭(`min_w(..)`)과 `.truncate()`를 보장하거나, 컬럼이 이미 전체 폭을 쓰는 표에서는 불필요한 앞 열을 두지 않는다.

### 7.4 인접(Sibling) 컴포넌트 일관성

- 같은 도메인이나 인접한 순간에 보이는 컴포넌트(예: 사이드바 세션 행 ↔ 탭 바의 탭 ↔ 상단 Jump 팔레트 항목, 또는 상태바 계정 스위처 ↔ 관리자 페이지 계정 탭)는 같은 아이콘, 같은 상태 점/스피너(`ui::status`), 같은 라벨 규칙(`sidebar::session_label`), 같은 단축키 표기를 공유해야 한다.

### 7.5 취소·복귀 경로 과부하 금지 (Don't Overload the Back-Out Path)

- `danger`(`destructive`)는 데이터를 잃거나 되돌릴 수 없는 동작 전용이다.
- **취소(Cancel), 닫기(Close), 건너뛰기(Skip)는 파괴적 동작이 아니다.** 사용자를 안전하게 이전 상태로 되돌리는 버튼이므로 조용한 `.ghost()` 버튼을 쓰고, 빨간색이나 불필요한 단축키 칩(`Esc` 배지 등)을 붙이지 않는다. 시각적 무게는 긍정 주 동작(`.primary()`)에 집중시킨다.

---

## 8. 화면 UX 리뷰 루브릭 및 결정 우선순위

UI 화면·스크린샷·PR을 검토할 때 아래 기준으로 판단한다.

1. **점진적 노출 (Progressive disclosure)**: 고빈도 동작은 바로 보이는 곳에 두고, 저빈도 동작은 컨텍스트 메뉴나 고급 섹션으로 옮긴다.
2. **동작 위계 (Action hierarchy)**: 주 동작(`.primary()`)은 위치와 스타일로 즉시 구분되어야 하며 보조 동작과 경쟁하지 않는다.
3. **클릭 수와 기본 포커스 (Click count & Default focus)**: 대화상자나 팔레트가 열릴 때 사용자가 바로 타이핑하거나 `Enter`로 제출할 수 있도록 입력칸에 포커스를 둔다. `Esc`는 언제나 안전하게 닫는다.
4. **정렬과 밀도 (Alignment & Density)**: 텍스트·라벨은 왼쪽 정렬, 수치·카운터·단축키·우측 컨트롤은 오른쪽 정렬한다. 카드 안에 또 카드를 중첩하지 않는다.
5. **접근성 및 테스트 가능성**: 모든 상호작용 요소에 안정적인 `id`, `.debug_selector(...)`, 필요 시 `.accessibility_label(...)`을 부여하고 `cx.reduce_motion()`을 존중한다.

### 이 가이드에 명시되지 않은 경우 (When This Guide Is Silent)

1. 데스크톱 UI 크레이트(`crates/krill-ui`, `crates/krill-app-core`, `crates/krill-app-shell`, `crates/krill-bots-ui`) 안의 가장 가까운 인접(sibling) 화면 코드를 확인하고 그 패턴을 따른다.
2. [`crates/krill-ui/src/ui/`](../crates/krill-ui/src/ui/mod.rs)와 `gpui-component`에 이미 준비된 프리미티브가 있는지 확인한다.
3. 색·치수·시각 문법 질문이면 [`ui/theme.rs`](../crates/krill-ui/src/ui/theme.rs)(라이트·다크 모두)에 시맨틱 토큰으로 추가한다.
4. 위 세 단계로도 해결되지 않거나 새 기능 노출 여부가 모호하면 임의로 발명하지 않고 사용자에게 먼저 묻는다.

---

## 9. 기계적 강제 (Automated Enforcement)

이 디자인 시스템은 문서에만 머물지 않고 `scripts/check.sh`(`cargo nextest run -p krill-ui`)에서 자동으로 검증된다([`crates/krill-ui/src/ui/theme.rs`](../crates/krill-ui/src/ui/theme.rs) 테스트 모듈):

1. **생 색상 및 임의 픽셀 글자 크기 차단 (`no_raw_colors_or_arbitrary_font_sizes_outside_ui_module`)**: 데스크톱 UI 크레이트(`crates/krill-ui`, `crates/krill-app-core`, `crates/krill-app-shell`, `crates/krill-bots-ui`, `crates/krill-app`) 아래의 모든 `.rs` 파일(`crates/krill-ui/src/ui/` 및 터미널 셀 렌더러 `crates/krill-app-core/src/terminal.rs` 제외)을 스캔하여 `gpui::rgb(`, `gpui::hsla(`, `gpui::black(`, `gpui::white(`, `gpui::transparent_black(`, `gpui::red(` / `green(` / `blue(` / `yellow(`, `ui::hex(`, `ui::hexa(`, 비수식 `hex(0x` / `hexa(0x`, 비허용 그림자 단계(`.shadow_xs(` / `.shadow_sm(` / `.shadow_md(` / `.shadow_xl(` / `.shadow_2xl(`), `.text_size(px(` 호출이 발견되면 테스트가 즉시 실패한다.
2. **문서-코드 토큰 동기화 검증 (`styleguide_doc_stays_in_sync_with_palette_and_tokens`)**: `Palette`의 모든 시맨틱 색 필드와 타이포그래피·반경·간격·프리미티브 식별자가 이 문서(`docs/STYLEGUIDE.md`)에 빠짐없이 문서화되어 있는지 검사한다.
3. **Orca 패리티 토큰 회귀 검사 (`orca_parity_tokens`, `palettes_distinguish_light_and_dark_surfaces`)**: 라이트·다크 대비와 주요 치수 상수가 흔들리지 않도록 보장한다.
4. **대비 회귀 검사 (`text_tokens_meet_wcag_aa_on_every_surface`, `focus_ring_meets_non_text_contrast_on_workspace_surfaces`)**: §3.1.1의 글자·표면 조합이 WCAG 4.5:1 미만으로 떨어지거나 워크스페이스 포커스 링 대비가 3.0:1(또는 `sidebar` 위 `border` 대비 2.25:1) 미만으로 떨어지면 실패한다.
5. **터미널 기본 테마 일치 (`krill_trench_terminal_matches_daemon_default`)**: 앱 `TERMINAL_DARK`와 데몬 `krill_proto::theme::DEFAULT`가 어긋나면 실패한다.
