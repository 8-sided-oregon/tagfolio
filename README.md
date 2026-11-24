# Tagfolio

Tagfolio is a keyboard-driven image gallery for Unix terminals that support the kitty graphics protocol. Browse a directory library, preview the selected image, and search by tags. SQLite stores all tags and file associations. Tagging leaves the original image bytes, embedded metadata, and modification time intact.

## Run

With a Rust toolchain and a C compiler installed, run these commands from the repository. SQLite is bundled.

```sh
cargo build --release --locked
./target/release/tagfolio init-config
./target/release/tagfolio
```

Open the gallery directly in kitty or a compatible terminal. The initial directory is `~/Pictures`. Edit `~/.config/tagfolio/config.toml` to choose your folders, then restart the gallery. The `init-config` command writes the example only when the file does not already exist. The gallery also works with defaults if you skip this step.

## Search and tag

Press **a**, type one or more space-separated tags, and press **Enter**. For example, `night city_lights artist:aya` adds three tags. Use **d** to remove tags. Names are case-insensitive and use underscores for spaces. The categories are `general` (the default), `artist`, `character`, `copyright`, and `meta`.

Press **/** to search. All positive terms must match. Prefix a term with `-` to exclude it.

| Query | Result |
| --- | --- |
| `night city_lights` | Images with both tags |
| `artist:aya -sketch` | Aya's images without the sketch tag |
| `is:untagged` | Images waiting for their first tag |
| `-is:untagged` | Images with at least one tag |

| Key | Action |
| --- | --- |
| ↑ / ↓ or j / k | Previous / next image |
| Page Up / Page Down | Move one page |
| g / G or Home / End | First / last image |
| a / d | Add / remove tags on the selected image |
| t | Show all tags. Scroll with ↑ / ↓ and close with Esc |
| / | Edit the search |
| Tab | Complete the current tag in a prompt |
| Enter / Esc | Submit / cancel a prompt |
| Ctrl-U | Clear the prompt |
| Esc while browsing | Clear the active search |
| r | Scan configured directories now |
| ? / q | Show controls / quit |

## Directory indexing

The gallery scans at startup and every 15 seconds while open. It supports JPEG, PNG, WebP, GIF, and BMP, and displays the first frame of animated files. Scans and preview decoding run in the background. New images appear automatically. Identical files share one gallery entry and tag set. Content hashes let tags follow renames and moves. Removing all copies hides the entry, and scanning the same bytes again restores its tags. A changed file gets the tags associated with its new content.

The scanner skips nested symbolic links. It continues past unreadable directories, files with unrecognized headers, and files changing during a scan. The status line shows the warning count and the first issue. If an image has a recognizable header but cannot be decoded, the preview displays an error and browsing remains available.

## Configuration and storage

See [config.example.toml](config.example.toml) for the complete settings. Paths support `~/` and paths relative to the configuration file. Configure `directories`, `recursive`, `include_hidden`, `extensions`, `scan_interval_seconds`, `sort`, `preview_max_pixels`, and the optional `database` path. Setting the interval to zero keeps startup and manual scans. The sort options are `name` and `newest_added` (most recently indexed content first).

The default database is `~/.local/share/tagfolio/library.sqlite3`. The config and data locations honor `XDG_CONFIG_HOME` and `XDG_DATA_HOME`. Use a separate database for each independently configured library. To index once from a script or use a different config:

```sh
./target/release/tagfolio --config ./collection.toml scan
./target/release/tagfolio --config ./collection.toml
```

The one-shot scan exits with a nonzero status if it encounters a warning. To back up the catalog, close Tagfolio and copy the database, or use SQLite's online backup command. The catalog stores references to the source images, so back those up separately.

## Development

Run `cargo test --locked` for checks covering file identity, tag persistence, filtering, configuration, and chunked image transfers. For the graphics wire format, see the [kitty terminal graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/).
