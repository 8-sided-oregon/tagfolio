# Tagfolio

Tagfolio is a keyboard-driven image and video gallery for Unix terminals that support the kitty graphics protocol. Browse thumbnails, inspect the selected image in a side panel, and search by tags. SQLite stores all tags and file associations. Tagging leaves the original image bytes, embedded metadata, and modification time intact.

## Disclaimer

This project was vibeslopped up with the slop machine GPT-6.2 Astra on high sloppin' capabilities. Only God and Sam Altman knows how this project functions. As a corollary, this project is entirely within the public domain (except for the files in /assets/). Please feel free to use it for whatever you'd like.

## Images

![Example 1](/assets/example_1.png)

![Example 2](/assets/example_2.png)

## Run

With a Rust toolchain and a C compiler installed, run these commands from the repository. SQLite is bundled.

```sh
cargo build --release --locked
./target/release/tagfolio init-config
./target/release/tagfolio
```

Open the gallery directly in kitty or a compatible terminal. The initial directory is `~/Pictures`. Edit `~/.config/tagfolio/config.toml` to choose your folders, then restart the gallery. The `init-config` command writes the example only when the file does not already exist. The gallery also works with defaults if you skip this step.

## Videos

Install FFmpeg with both `ffprobe` and `ffmpeg` on your `PATH`, then set the player before launching Tagfolio, for example `export MEDIA_PLAYER='mpv --keep-open=yes'`.

The scanner probes local files for a video stream. MP4, WebM, AVI, MKV, MOV, and other formats work according to your FFmpeg build. Both the cached thumbnail and the preview show the first decoded frame. Press **o** to open the original file in `MEDIA_PLAYER`, or **Shift-O** to edit that command. **y** copies the first frame as a PNG, and **Shift-Y** copies the file path. Images and animated GIFs still open in `IMAGE_VIEWER`.

The existing `extensions` setting controls images. By default, video discovery also checks files with unusual or missing extensions. Set `video_extensions = ["mp4", "webm"]` to restrict candidates in a mixed directory, or `video_extensions = []` to turn video discovery off. Files containing only audio or album art are skipped.

## Search and tag

Press **a**, type one or more space-separated tags, and press **Enter**. For example, `night city_lights artist:aya` adds three tags. Use **d** to remove tags. Names are case-insensitive and use underscores for spaces. The categories are `general` (the default), `artist`, `character`, `copyright`, and `meta`.

Press **/** to search. All positive terms must match. Prefix a term with `-` to exclude it.

| Query | Result |
| --- | --- |
| `night city_lights` | Images with both tags |
| `artist:aya -sketch` | Aya's images without the sketch tag |
| `is:untagged` | Images waiting for their first tag |
| `-is:untagged` | Images with at least one tag |

Press **?** (Shift+/) to search filenames and directories with one regular expression. For example, `^scan_[0-9]+\.png$` matches filenames, `^Tokyo$` matches a directory name, and `(?i)tokyo/.*\.jpg$` matches JPEG paths under Tokyo regardless of case. The search checks each active copy and shows one matching path per image.

Press **Enter** to apply the search in either view. Submitting a new search replaces the current filter. **Esc** or **C-g** cancels editing, or clears the active filter while browsing.

## Gallery and keyboard controls

The gallery opens with thumbnails and a fitted preview of the selected image. Select an animated GIF to play it in the preview pane. Thumbnails show the first frame. Press **p** to hide or show the full image panel and **v** to switch between thumbnails and the filename list. Both views share the current selection and search filter. Set `view = "list"` or `preview_panel = false` in the configuration to change the startup layout.

In thumbnail view, **+** makes tiles larger and **-** makes them smaller. The grid keeps the selected image visible as it reflows. With the preview open, the arrow keys move its left and bottom edges. With the preview hidden, the arrows navigate the library. Sizes are remembered for the current session.

Press **s** in either view to cycle from filename (A–Z) to date added (newest first), then file modification time (newest first), and back to filename. The header shows the current order. Your selection and search stay active. Date added follows when each distinct item first entered the library. Modification time comes from the file shown, including when a path search selects a particular copy.

Emacs navigation works in both layouts. **C** means Ctrl and **M** means Alt.

| Action | Keys |
| --- | --- |
| Cycle sort order | s |
| Enlarge / shrink thumbnails | + / - |
| Widen / narrow the preview | ← / → |
| Shorten / lengthen the preview vertically | ↑ / ↓ |
| Move across images | h / l, C-b / C-f |
| Move between rows | k / j, C-p / C-n |
| Page up / down | Page Up / Page Down, M-v / C-v |
| First / last image | Home / End, g / G, M-< / M-> |
| Search by tag / filename or directory regex | / or C-s for tags, ? for regex |
| Clear the active search | Esc or C-g |
| Add / remove tags | a / d |
| Copy the selected image / its absolute path | y / Shift-Y |
| Open the selected file / edit its viewer command | o / Shift-O |
| Rename the selected file | r |
| Copy the selected file’s tags | t |
| Bulk tag the library | B |
| Submit / cancel a prompt | Enter / Esc or C-g |
| Complete a tag | Tab |
| Move within a prompt | C-a / C-e for start / end, C-b / C-f for characters, M-b / M-f for words |
| Delete in a prompt | C-d forward, Backspace backward, C-k to end, C-u to clear |
| Rescan, help, quit | Shift-R, F1, q or C-c |

In either view, press **y** to copy the selected image to the system clipboard as a full-resolution PNG. Animated images use their first frame. Press **Shift-Y** to copy the absolute path as plain text. Press **t** to copy all tags on the selected file as a space-separated line you can paste into a tag prompt. The status line reports when the copy finishes. On X11, install `xclip`. On Wayland, install `wl-clipboard` for `wl-copy`. On macOS, Tagfolio uses the system pasteboard.

Set `IMAGE_VIEWER` in the environment that launches Tagfolio, for example `export IMAGE_VIEWER='feh --auto-zoom'`. Press **o** to launch that viewer with the selected image. **Shift-O** puts the same command in the minibuffer. Edit the program, flags, or path and press **Enter** to run it with `/bin/sh`. Filenames are quoted automatically. For paths containing control characters or invalid UTF-8, the command uses `"$1"` to pass the exact path. **Esc** or **C-g** cancels.

Press **r** to edit the selected filename, including its extension. **Enter** renames that file in its current directory. Existing destination names produce an error and leave the minibuffer open for correction. Tags stay with the image content. The library's extension and hidden-file filters apply to the new name. **Shift-R** rescans manually.

## Bulk tagging

Press **B** and enter two regular expressions, pressing **Enter** after each. The first matches the filename including its extension. The second matches the name of its immediate parent directory. Leave either field empty to use just the other expression. Matching is case-sensitive by default. Use `(?i)` for a case-insensitive pattern.

For example, enter `(?i)^scan_.*\.png$` and then `^Tokyo$` to select PNG scans in folders named Tokyo. The final prompt gives the number of distinct matching images. Type `tokyo scan` and press **Enter** to add both tags in one SQLite transaction, or press **C-g** to cancel. The match covers all indexed paths in the library, including duplicate copies, regardless of the current tag search. Each distinct image is tagged once.

## Directory indexing

The gallery scans once at startup. On Linux, inotify reports media file additions, moves, removals, completed writes, and changes to watched directories. Nearby events share a rescan, and arrivals during a scan queue another pass. An idle library does no periodic rescanning. On other Unix systems, use **Shift-R** to refresh after startup. It supports JPEG, PNG, WebP, GIF, BMP, and local videos detected by FFmpeg. Scans and preview decoding run in the background. New images appear automatically. Identical files share one gallery entry and tag set. Content hashes let tags follow renames and moves. Removing all copies hides the entry, and scanning the same bytes again restores its tags. A changed file gets the tags associated with its new content.

The scanner skips nested symbolic links. It continues past unreadable directories, files with unrecognized headers, and files changing during a scan. The status line shows the warning count and the first issue. If an image has a recognizable header but cannot be decoded, the preview displays an error and browsing remains available.

## Configuration and storage

See [config.example.toml](config.example.toml) for the complete settings. Paths support `~/` and paths relative to the configuration file. Configure `directories`, `recursive`, `include_hidden`, `extensions`, `watch`, `view`, `preview_panel`, `sort`, `preview_max_pixels`, and the optional `database` path. Set `watch = false` for startup and manual scans only. Older `scan_interval_seconds` settings still load. A positive value enables event watching on Linux and zero disables it. An explicit `watch` setting takes precedence. Set `sort` to `name`, `newest_added`, or `newest_modified` to choose the startup order.

Tagfolio saves thumbnails as you browse. Returning to a page or restarting the app reuses its encoded thumbnails. The cache is keyed by image content, so copies and renames share a thumbnail. The full-image panel loads from the original file. For animated GIFs, Tagfolio streams frames to Kitty, which handles playback timing and looping. GIF frames with an unspecified delay display for 100 ms.

The thumbnail cache is `$XDG_CACHE_HOME/tagfolio/thumbnails-v1.sqlite3`, defaulting to `~/.cache/tagfolio/thumbnails-v1.sqlite3`. Set `thumbnail_cache_dir` to choose another directory. To reclaim space, close Tagfolio and delete that cache file. Thumbnails regenerate on demand, and tags stay in the library database. If the cache is unavailable, the gallery generates thumbnails in memory.

The default database is `~/.local/share/tagfolio/library.sqlite3`. The config and data locations honor `XDG_CONFIG_HOME` and `XDG_DATA_HOME`. Use a separate database for each independently configured library. To index once from a script or use a different config:

```sh
./target/release/tagfolio --config ./collection.toml scan
./target/release/tagfolio --config ./collection.toml
```

The one-shot scan exits with a nonzero status if it encounters a warning. To back up the catalog, close Tagfolio and copy the database, or use SQLite's online backup command. The catalog stores references to the source images, so back those up separately.

## Development

Run `cargo test --locked` for checks covering file identity, tag persistence, filtering, configuration, and chunked image transfers. For the graphics wire format, see the [kitty terminal graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/).
