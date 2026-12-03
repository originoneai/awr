# AWR 3D-Live

Real-time 3D multi-project city visualization for **AWR (Agent Work Runtime)**, styled after *Cities: Skylines II*. Each AWR project becomes a distinct urban district, each task becomes an individual building lot, active sessions become a human project owner + model-specific AI Agent construction crews, and inter-project relationships render as highways, high-speed rail, metro tunnels, and dual-runway air routes.

> **Roadmap note:** This PR ships `tools/3d-live/` as a zero-dependency standalone frontend tool you can pull and launch immediately. In the next release, personal AWR local startup will serve both **Project Progress Overview (PPO)** and **3D-Live** side by side out of the box.

## Quick Start

Requires **Node.js 20+** and the `awr` CLI installed on `PATH` (or configured via `.awr/runtime-binding.json`). No `npm install` step is needed.

```sh
cd tools/3d-live
npm start
```

Or launch directly with the helper script:

```sh
./tools/3d-live/start.sh
# Optional flags:
./tools/3d-live/start.sh --project /path/to/your/awr-project --port 4190
```

Then open **<http://127.0.0.1:4190>** in your browser.

### Optional Custom Region Configuration

On first startup, if `tools/3d-live/region.json` does not exist, `server.mjs` queries `awr overview projects --json` and writes a local gitignored `region.json` with your registered projects.

To curate specific projects or declare explicit inter-project links (`rail`, `highway`, `flight`, `metro`), copy the template and edit it:

```sh
cp tools/3d-live/region.example.json tools/3d-live/region.json
```

You can also hide or restore any project directly inside the browser via the **`筛选项目`** button or the `✕` toggle on each district row (persisted in `localStorage`).

## Highlights

- **Sculpted Regional Terrain & Horizon (`public/terrain.js`)**: Continuous 19.2 km procedural heightfield with coastal bays, winding river valleys, graded district plateaus, forested foothills, and distant mountains fading into daylight, golden-hour, or night atmospheric fog.
- **5 Project-Driven Urban Planning Archetypes (`public/city-model.js`)**: Automatically selects `radial` (ring boulevards & central roundabout), `organic` (S-curve waterfront boulevard), `spine` (freight corridor & octagonal beltway), `diagonal` (45° European avenue), or `campus` (landscaped loop courtyard) based on project size and morphology—with guaranteed zero-overlap 2D OBB placement.
- **Inter-Project Transport Network (`public/app.js`)**: A\* obstacle-avoiding highway viaducts docked flush onto real city streets with unified inter-city/city traffic and car-following spacing, dual-runway one-way aviation with ATC separation and realistic takeoff/flare physics, and illuminated metro stations with animated trains.
- **Boss & Model-Specific AI Agent Crews (`scripts/build_city_kit.py`)**: Human project owner (`boss_owner`) supervising articulated hammering Claude / Gemini / Codex Agent workers with parabolic spark bursts on open construction decks, plus 10-level aging (1 level per 2.5 days; completed buildings never decay).
- **Strictly Read-Only on AWR**: Reads snapshots through `awr overview snapshot --json` and never writes to `.awr/state.db*` or authoritative project sources.

## Verification & Asset Rebuild

Run the pure-Node layout & model test suite (uses synthetic fixtures):

```sh
cd tools/3d-live
npm test
```

To rebuild `public/assets/city_kit.glb` after editing `scripts/build_city_kit.py` (requires Blender 4.2+ / 5.x):

```sh
blender --background --python tools/3d-live/scripts/build_city_kit.py
```
