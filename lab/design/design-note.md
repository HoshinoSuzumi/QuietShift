# QuietShift — Visual Design Note (Windows 11 · Rust + Slint · 960×650)

## 1. Two Candidate Directions

### Direction A: 「晨雾青瓷」 Porcelain Mist (Light-first Precision)
- **Visual Character**: Warm alabaster canvas (`#F6F7F9`), pure white flat cards (`#FFFFFF`) with crisp `#E4E7EC` hairlines, slate-ink CJK text (`#141820`), Teal-Jade active accent (`#0E8A78`).
- **Strengths**: Calm Dieter-Rams-like OEM utility look; high daytime readability.
- **Trade-off**: Glaring when opened from the system tray during dark-mode coding sessions or full-screen gaming at night.

### Direction B: 「玄石微光」 Obsidian Instrument (Dark-first Telemetry) — **Selected**
- **Visual Character**: Studio-instrument dark graphite surfaces (`#111317` canvas, `#161920` nav rail, `#1A1E27` cards) separated by crisp `1 px` borders (`#262C38`) rather than blur/shadows, paired with cool Teal-Cyan (`#2DD4BF`) primary accent and distinct semantic mode colors.
- **Why Selected**: Fits Windows 11 Dark Mode, dark IDEs/terminals, and games naturally; makes live mode colors, priority deltas (`正常 → 低`), and error banners instantly scannable without tray-popup glare; renders cleanly and identically across Slint's Skia/FemtoVG/Software backends.

---

## 2. Color Tokens (Obsidian Instrument)

| Role | Hex | Usage |
|---|---|---|
| `bg-canvas` | `#111317` | Main content viewport |
| `bg-rail` | `#161920` | Left navigation rail (`196 px`) |
| `bg-surface` | `#1A1E27` | Primary cards, table container |
| `bg-inset` | `#13161D` | "原因" explanation strip, segmented track |
| `bg-hover` | `#232834` | Active nav item, interactive row hover |
| `border-subtle` | `#252A36` | Dividers, rail edge, table rows |
| `border-card` | `#2C3342` | Card outlines, controls |
| `text-primary` | `#F0F3F7` | Titles, mode name, process names |
| `text-secondary` | `#96A0B2` | Explanations, subtitles, table headers |
| `text-muted` | `#667085` | Timestamps, inactive metadata |
| `accent-daily` | `#2DD4BF` (tint `#152C2C`) | Active / Daily Desktop (`monitor.svg`) |
| `accent-game` | `#818CF8` (tint `#1E2038`) | Game Mode (`game.svg`) |
| `accent-heavy` | `#F59E0B` (tint `#2D2315`) | Heavy Work / Agent CPU (`cpu.svg`) |
| `accent-away` | `#4ADE80` (tint `#162B1F`) | Away / Eco Mode (`leaf.svg`) |
| `state-observe` | `#FBBF24` (tint `#2E2614`) | Observe / Dry-run (`observe.svg`) |
| `state-paused` | `#94A3B8` (tint `#202530`) | Paused / Restored (`pause.svg`) |
| `state-error` | `#F87171` (bg `#2B171A`, border `#7F1D1D`) | Clear inline error banner (`alert.svg`) |

---

## 3. Shapes, Spacing & Typography (`960 × 650 px`)

- **Grid & Radii**: 4/8 px spacing scale (`20 px` page padding, `14 px` vertical section gap, `12 px` card grid gap). Cards `12 px` radius; inset strips & buttons `8 px` radius; status pills `999 px` (or `6 px` for process/priority tags).
- **Fonts**: `"Microsoft YaHei UI"` for Simplified Chinese UI; `"Cascadia Mono"` / `"Consolas"` for PIDs, timestamps, CPU %, and priority deltas.
  - `22 px` Bold: Current mode headline & KPI numerals
  - `16 px` SemiBold: Top bar view title
  - `14 px` SemiBold: Card headers
  - `13 px` Regular/Medium: Nav labels, "why" sentence, process rows
  - `12 px` Regular: Badges, table headers, error details (`11 px` timestamps)
- **Window Shell (`960 × 650`)**:
  - **Left Rail (`196 px`)**: Brand header (`64 px`: `24 px` `logo.svg` + `QuietShift` + `静移`), 4 nav items (`40 px` height, `18 px` icons, `3 px` left active accent bar), bottom engine heartbeat footer (`56 px`).
  - **Persistent Top Bar (`56 px`, `764 px` wide)**: View title + live sampling summary on left; **always-accessible 3-way segmented switch** on right: `[ 自动接管 ] | [ 仅观察 ] | [ 暂停 ]` (`32 px` height, icons `play.svg` / `observe.svg` / `pause.svg`) so pause/observe is always one click away from any tab.
  - **Conditional Error Banner**: Appears directly under top bar (`min-height: 44 px`, `#2B171A` bg, `#7F1D1D` border, `alert.svg`) stating what failed (e.g., `ACCESS_DENIED` on elevated process), count affected, and a right-aligned `查看详情` / `重试` button.
  - **Overview (`概览`) Priority Hierarchy**:
    1. **Hero Mode Card (`~148 px`)**: `40×40` tinted mode icon + large mode title (`日常桌面 · Agent 退让`) + active duration chip + embedded `#13161D` **"原因" callout strip** directly explaining trigger signals and applied policy.
    2. **3-Column KPI Strip (`76 px`)**: `已调整进程`, `前台与系统负载`, `策略状态 / 上次切换`.
    3. **What Changed Feed (`flex-fill`, `~250 px`)**: `近期优先级变更` table (`36 px` rows) with `时间` · `进程/标签` · `优先级变更 (正常 → 低)` · `触发原因`, plus `仅异常` filter and one-click `全部还原`.

---

## 4. SVG Asset Inventory (`lab/design/`)

All UI icons share a `24×24` viewBox, `1.75` rounded stroke, `#E6EDF5` default stroke (works directly on dark surfaces and tints cleanly via Slint `Image { colorize: ...; }`), with zero external deps, CSS, filters, or raster data.

- `logo.svg` — `32×32` full-color stepped priority-shift emblem, even-pixel-aligned for razor-sharp `16×16` Windows 11 tray legibility on both dark and light taskbars.
- `nav-overview.svg`, `nav-processes.svg`, `nav-rules.svg`, `nav-settings.svg` — Primary left-rail navigation (`18×18`).
- `monitor.svg`, `game.svg`, `cpu.svg`, `leaf.svg` — Mode icons for Daily Desktop, Game, Heavy Work / Agent CPU, and Away / Eco (`20–22 px`).
- `play.svg`, `observe.svg`, `pause.svg`, `alert.svg` — Persistent top-bar one-click state controls (`16 px`) and inline error banner (`18 px`).
