# Global leftover scan (Restos / Leftovers)

The **Leftovers** section in the sidebar's Tools group answers a different question from the
existing per-program leftover scan. After an uninstall, RID knows which program was removed and
looks for its folders, registry keys, shortcuts and services. The global scan has no such anchor:
it has to find what is left of *any* program that is no longer installed, including old data
folders abandoned a long time ago, plus regenerable download/build caches left by programming
tools.

This document records the research behind this feature, the safety model, the exact categories and
the limits. The implementation lives in [`client/crates/rid-core/src/orphans.rs`](../client/crates/rid-core/src/orphans.rs),
with the Tauri commands in [`client/crates/rid-app/src/main.rs`](../client/crates/rid-app/src/main.rs)
and the window in [`client/crates/rid-app/ui/src/LeftoversView.vue`](../client/crates/rid-app/ui/src/LeftoversView.vue).

## Research: how other tools do it

| Project | License | Idea worth keeping | What RID does differently |
| --- | --- | --- | --- |
| [Bulk Crap Uninstaller](https://github.com/BCUninstaller/Bulk-Crap-Uninstaller) | Apache-2.0 | Established per-program leftovers and orphaned-application detection; leftovers are tied to evidence about the removed program. | RID already had the per-program scan. The global scan adds the missing cross-program view instead of replacing it. |
| [OpenUninstaller](https://github.com/eco-null/OpenUninstaller) | MIT | `LeftoverScanner.Orphans.cs`: build an inventory of installed programs and Store packages, compare candidates with loose `NameClaims`, scan folders, top-level HKCU keys, broken shortcuts, unregistered Store package data and tasks. Only broken targets on a **present fixed drive** are strong; folders are low unless empty. Bounded scans, no full-hive walks. | RID adopts the ownership index, vendor-folder handling, present-fixed-drive rule and caps. RID also adds services, broken uninstall entries, Steam/installer-cache checks, Windows execution-history protection and its existing quarantine/safety pipeline. |
| [OrphanScout](https://github.com/pcguywilson/OrphanScout) | MIT | Inventory across uninstall registry, Steam, Epic, GOG, Store, Ubisoft, EA and Xbox; running processes and shortcuts protect live folders. Windows run history (MuiCache, AppCompat, UserAssist, BAM) tells whether a remembered executable still exists; missing ones point at old data. Shows warnings for saves and Program Files. | RID uses MuiCache and the AppCompat store as advisory signals: an **existing** remembered executable protects its folder and name, while a **missing** one adds evidence to a candidate folder. UserAssist/BAM and the external Ludusavi save manifest are not bundled. |
| [Ghostlist](https://github.com/Teknesyum/Ghostlist) | Public GitHub repository | Weighted evidence and confidence; "unreadable is not missing" is recorded as inconclusive and caps confidence. Only high-confidence, multi-evidence findings participate in bulk fixing. Leftover folders never auto-fix. User data (documents, saved games, AppData) is treated carefully. | RID uses the same conservative principle: unreadable paths are never reported as missing, folder/registry/Store/Steam/cache findings are **never preselected**, and only structurally broken references are ticked. |
| [LeftoverSweeper](https://github.com/HiddenOnLies/LeftoverSweeper) | MIT | Build the inventory of what is alive, then flag what is not in it. A folder changed within 30 days drops confidence; publisher folders are checked per product; nothing is brute-force deleted. | RID applies the 30-day recency penalty, checks publisher containers product by product, and sends approved removals to the same restorable quarantine. |
| [Exorcist](https://github.com/swaroopstack/Exorcist) | MIT | Installed index cache, live-executable veto, vendor/runtime ignore list, unknown folders stay out of bulk clean; recycle/quarantine instead of permanent delete. | RID runs live and is native Rust; its safety is based on `safety::check_path`/`check_key`/`check_task` and the quarantine manifest rather than a folder-name list. |
| [Pearcleaner](https://github.com/alienator88/Pearcleaner) | Source-available / fair-code | Reverse path search: find locations that belong to installed apps, then treat remaining locations as orphaned. Per-app include/exclude conditions refine matches. | RID's "alive inventory" is the same reverse-search idea adapted to Windows registry, shortcuts, tasks, services and package data. |
| [Uninstalr](https://uninstalr.com/) | Closed source | Whole-system discovery of installed apps and leftovers is useful, but name matching alone is noisy. | RID keeps name matching as review-only evidence and relies on structural breakage for default selection. |

The audit that motivated this feature was a manual PowerShell pass over this machine: uninstall
entries, services, Run keys, scheduled tasks, shortcuts, AppData/ProgramData/Program Files folders,
Package Cache, AppX package data, Steam libraries and execution history. The feature turns that
workflow into a repeatable, bounded, reversible scan.

## What the scan treats as "alive"

Before looking for leftovers, RID builds one ownership index from:

- installed programs from `inventory::list_full()` (registry, MSI, Store, Steam, Scoop, Chocolatey):
  display names, publishers, install locations, uninstaller paths, icons and MSI product codes;
- registered Store package family names, including the package repository (so framework/system
  packages the public list filters out still protect their data);
- running processes and their executable folders;
- existing Start Menu/Desktop shortcuts;
- existing Run/RunOnce entries and Startup-folder shortcuts;
- scheduled tasks with a single `Exec` action;
- Win32 services and their existing binaries;
- existing executables remembered by MuiCache and the AppCompat Compatibility Assistant store.

Names are compared in two ways: a compact alphanumeric form and distinctive tokens. Generic words
(`setup`, `update`, `client`, `pro`, company suffixes, ...) are dropped, short ASCII tokens are
ignored, and CJK names of two or more characters are allowed. Publisher names are kept separate so a
vendor folder such as `Program Files\Vendor\Product` is only descended when it contains a live
installed path; an unowned product sibling can then be offered without offering the vendor folder
itself. Layered data (for example `Godot\app_userdata\<Game>` or `LocalLow\Vendor\Game`) is
skipped when a descendant folder is claimed by an installed product.

Developer caches use a fixed list of default Windows locations rather than name matching. Only
the cache subfolders of each tool are examined: npm (`Local\npm-cache`), pnpm (`Local\pnpm\store`,
`Local\pnpm-store` and `Local\pnpm-cache`), Yarn (`Local\Yarn\Cache` and `Local\Yarn\Berry\cache`), Bun
(`~/.bun/install/cache`), Cargo (`~/.cargo/registry/cache`, `~/.cargo/registry/src`, `~/.cargo/git`),
Rustup (`~/.rustup/downloads`, `~/.rustup/tmp`), pip (`Local\pip\Cache`), Go (`Local\go-build`), NuGet
(`~/.nuget/packages`, `Local\NuGet\v3-cache`), Gradle (`~/.gradle/caches`), Maven (`~/.m2/repository`),
Playwright (`Local\ms-playwright`) and Composer (`Local\Composer`). Toolchains, global package installs
(Cargo's bin, npm global packages) and project-local folders such as `node_modules` or `target` are never
offered.

## Categories and default selection

Each finding has a category, a reason, a 0-100 score and a `certain` flag. **Only structural
breakage and old empty folders can reach a high score; only broken references are preselected.**
Folders (including empty ones), registry keys, Store data, Steam folders, installer cache and
developer caches are always unchecked by default for review. The header category selector filters
the list by group; removal only touches rows that the current group and search show. Only a group
made entirely of broken references has a tick-all box: review-only items are ticked one by one. The
sidebar count is the number of broken references, not of everything listed.

| Category | Reason | When it is offered | Default ticked | Score |
| --- | --- | --- | --- | --- |
| Shortcut | `broken_shortcut` | `.lnk` on a Start Menu or Desktop whose target is missing on a present fixed drive, is not under Windows, and is not inside a live owned folder; or an advertised MSI shortcut whose product Windows Installer has no record of (an advertised product has no uninstall entry but is still registered, and its shortcut installs it on demand). | Yes | 100 |
| Startup | `startup_target_missing` | Run/RunOnce value or Startup-folder shortcut whose absolute executable is missing on a present fixed drive and not under Windows/owned paths. | Yes | 100 |
| Scheduled task | `task_target_missing` | Non-Microsoft task with exactly one `Exec` action whose absolute executable is missing on a present fixed drive and not owned. Tasks with multiple actions or COM handlers are skipped. | Yes | 100 |
| Service | `service_binary_missing` | Win32 own/share-process service (not a driver) whose absolute `ImagePath` binary is missing on a present fixed drive and not under Windows/owned paths. | Yes | 95 |
| Broken uninstall entry | `uninstall_entry_broken` | An installed-list entry RID already marks `broken` (non-MSI uninstaller missing and install folder missing/absent), under an allowed Uninstall registry key. | Yes | 95 |
| Folder | `folder_empty` | Unclaimed folder in scanned roots with zero entries (reparse points are skipped). Recent empty folders score 70, old ones 95. | No | 70 / 95 |
| Folder | `folder_no_owner` | Unclaimed folder in Program Files, Local\Programs, Local, Roaming, LocalLow or ProgramData. Base 55; +10 if unchanged for 90 days, +15 for 180 days, -20 if changed in the last 30 days, -10 if it still contains executables/libraries. | No | 20-85 |
| Folder | `folder_previous_program` | Same as above, and the leaf name matches the executable stem of a program Windows ran before that no longer exists (MuiCache/AppCompat). | No | +15 bonus |
| Registry | `registry_no_owner` | Top-level `HKCU\Software\<vendor>` or `HKCU\Software\WOW6432Node\<vendor>` key that no installed program/publisher claims and that passes the exclusion list. HKLM top-level keys are deliberately not swept blindly. | No | 50 |
| Store data | `store_data_unregistered` | `Local\Packages\<Name>_<publisherId>` whose family is not in the registered package repository, with system-package prefixes excluded. Skipped if the package list is empty. | No | 65 / 80 / 90 |
| Steam | `steam_folder_unowned` | Folder under any Steam library `steamapps\common` that no `appmanifest_*.acf` install directory names, excluding shared Steam folders. | No | 65 / 80 / 90 |
| Installer cache | `msi_cache_orphan` | `ProgramData\Package Cache\{GUID}[v...]` that holds no files, whose GUID is not referenced by any Uninstall key/value, not a packed product record under Windows Installer Products/UserData, and passes safety. Folders with files are not offered: a bundle (Windows SDK, Visual C++) names its package folders by its own id rather than the product code, so their cabinets may still serve an installed product's repair. Skipped if the registry could not be fully read. | No | 85 |
| Programming cache | `dev_cache` | Existing folder in the fixed default cache locations above that passes resolution and safety; cache contents are regenerable by the tool. | No | 90 |

A finding is never produced when a probe fails with access denied or an I/O error other than
"not found": unreadable is treated as unknown, not missing.

## Safety and undo

- Scanning is read-only.
- Every folder candidate is walked once by a worker pool (up to 8 threads) for size, document count,
  newest modification time and executable presence. Reparse points/junctions are skipped. Caps:
  4,000 children per root, 400 children per vendor container, 5,000 shortcuts/tasks/services, and
  200,000 entries per measured folder.
- Candidate paths/keys/tasks must pass `safety::check_path`, `safety::check_key`,
  `safety::check_value` or `safety::check_task` during the scan, and the same checks run again at
  removal time.
- Start menu/desktop shortcuts, startup values/files, registry keys/values and services are removed
  through the existing quarantine (`ops::remove`): files are moved on the same volume, registry keys
  are exported to `.reg`, services are exported then deleted. Approved removals can be restored from
  **Quarantine**; the user's "delete permanently" preference is honored only after quarantine.
- Scheduled tasks are backed up as XML (from `Windows\System32\Tasks` with a `schtasks /Query /XML`
  fallback) and unregistered; restore re-creates them with `schtasks /Create /XML`.
- `safety::check_task` rejects malformed paths and every task under `\Microsoft`; drivers and
  kernel services are never offered; service and task removal still go through the existing
  elevated manifest and administrator-only checks.

## Deliberate limits

- No large-file, duplicate-file, old-installer-in-Downloads or general junk scanning; the feature
  is about program remnants, abandoned program folders and regenerable tool caches.
- No Store package uninstall or Windows Update/driver cache cleanup.
- No full-drive walk; only the standard known roots, registered Steam libraries and the fixed
  default developer-cache locations above are inspected. Network/removable drives are not treated
  as present fixed drives. Custom cache paths configured through environment variables
  (`CARGO_HOME`, `NPM_CONFIG_CACHE`, `PNPM_HOME`, `GOCACHE`, ...) are not followed.
- User profile roots, Documents, Downloads, Desktop and the Start Menu themselves are never offered;
  only certain entries inside Start Menu/Desktop (shortcuts) are candidates.
- Folder contents that look like documents are counted and shown; any non-empty folder stays
  review-only regardless of score. Game saves and other unknown user data are not auto-deleted.
- UserAssist/BAM, Ludusavi manifests and per-item persisted ignore lists are not implemented in this
  iteration. The UI keeps the ticked set while switching views and across rescans for rows that
  still exist, so a failed removal stays ticked for retrying.
- HKLM top-level vendor keys are not heuristically swept; the per-program scanner and rules cover
  them with product evidence, and broken MSI/uninstall/service/task findings still reach HKLM.
- The generic Scan Again button rescans the machine; there is no background watcher.

## Verification

- `cargo test -p rid-core orphans` (10 tests) covers token claims, package/opaque names, cache GUID
  parsing, folder scoring (recency/staleness/empty/executables/history), installed-owner exclusion,
  vendor container descent, empty-folder review-only behavior, a real Startup-folder broken
  shortcut, broken uninstall entries surviving the allowed-target filter, and developer caches
  (npm and Cargo paths offered review-only and not duplicated as generic folders).
- `safety::tests::scheduled_task_paths_are_checked` covers task-path allow/deny cases;
  `ops::tests::orphan_scan_targets_go_through_quarantine_and_restore` removes a scan finding
  through the quarantine and restores it.
- The full `cargo test -p rid-core` suite reports 95 passed and 1 pre-existing failure:
  `ops::tests::purging_a_batch_with_a_file_in_use_leaves_nothing_behind_in_quarantine` fails on
  an unelevated shell because scheduling delay-until-reboot deletion needs the privilege; the
  same failure occurs on the base commit.
- `vue-tsc --noEmit` and `vite build` succeed for the window and all five languages;
  `cargo check -p rid-cli` and `cargo check -p rid-app` succeed.
- A real Tauri window smoke run on 2026-12-17 opened **Restos** in Spanish and auto-scanned 29
  locations in about 12 seconds, listing 140 review-only candidates (26.66 GB). The new category
  selector filtered **Cachés de programación** down to 14 rows (Gradle, npm, Bun, Maven, Cargo,
  pip, Playwright, Go, pnpm, ...), all unchecked and showing the regenerable-cache note; an empty
  category showed "No hay restos en esta categoría." No deletion was performed in the smoke run;
  quarantine removal and restore are covered by the ops test above.
