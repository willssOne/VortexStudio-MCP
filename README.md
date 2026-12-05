# VortexStudio-MCP

An [MCP](https://modelcontextprotocol.io) server that lets AI assistants work on [Vortex](https://playvortex.io) games. It reads and edits Vortex Studio projects (`.vrtx`), knows which parts of the Roblox style Luau API Vortex actually has, and lints scripts for the mistakes models tend to make when they assume full Roblox.

> Unofficial community project, not affiliated with or endorsed by Vortex.

> **This is a fork** of [xRookieFight/VortexStudio-MCP](https://github.com/xRookieFight/VortexStudio-MCP) for Vortex Studio 0.11. The server reads and writes **format version 10** only (upstream v1.1.0 handles versions 4 and 5), and it can drive the running Studio.

## What it can do

**Understand a project**

* `project_info`, `list_instances`, `get_instance`, `find_instances` show the instance tree with every stored property and attribute.
* `read_script` and `search_scripts` read and grep all Luau code.
* `check_project` lints every script and flags duplicate sibling names.

**Write correct Luau**

* `api_overview`, `api_search` and `api_get` cover the services, classes, datatypes, enums, globals, libraries and engine limits Vortex exposes.
* `lint_luau` catches syntax errors, Roblox APIs Vortex lacks, unknown enum items and client or server only APIs used on the wrong side.

**Edit a project**

* `new_project`, `create_instances`, `set_properties`, `move_instance`, `duplicate_instance`, `delete_instances`, `write_script`, `replace_in_scripts`.
* `export_scripts` and `import_scripts` move all scripts to a folder of `.luau` files and back.
* `diff_project`, `list_backups` and `restore_backup` show and undo changes.

Interfaces can be built and edited too (`ScreenGui`, `Frame`, `TextLabel`, `TextButton`, `UICorner` and so on): on interface objects `Position` and `Size` are `[scaleX, offsetX, scaleY, offsetY]`.

Every edit backs the project up into `.vrtx-backups/` next to it, writes atomically and reads the new bytes back before replacing the file. A file with a value type this reader doesn't know is refused, not guessed at.

**Drive the running Studio** (Linux only, see below)

* `load_open_place` gets the place that is open right now, unsaved changes included, as a file the tools above can read.
* `import_into_open_place` adds a file's instances to the open place; `open_in_studio` opens a file as a new project.
* `playtest_start` and `playtest_stop`.
* `studio_screenshot` returns a picture of the editor, the playtest or a file dialog. Script output is in the editor's Output panel.
* `studio_status`, `studio_click`, `studio_drag`, `studio_look`, `studio_scroll`, `studio_key`, `studio_type` to play the game and use the interface.

**Account assets** (Linux only)

* `list_assets` shows the images, models or sounds on your account with their ids.
* `upload_image` and `upload_model` upload new ones and return the id to use in `ImageLabel.Image`, `Decal.Texture` or `MeshPart.MeshId`. The file tools take the plain number and store it the way Studio does (`/texture/<id>`, `/mesh/<id>`; the mesh form hasn't been checked in Studio yet).

They use the same API as create.playvortex.io, with your login from the **Zen** browser: only the `session_token` cookie of playvortex.io is read (with `sqlite3`), passed to `curl` on stdin and sent only to `https://playvortex.io`. `VORTEX_COOKIES_DB` can point at another Firefox-style `cookies.sqlite`. Sounds can't be uploaded here because that costs Volts.

### Requirements for driving Studio

* Vortex Studio running under **Wine** on **Hyprland**, with the default `Z:` drive.
* `hyprctl` and `grim` for finding and capturing windows.
* `zig` or `x86_64-w64-mingw32-gcc`: [helper/vsctl.c](helper/vsctl.c) is compiled on first use into `~/.cache/vortexstudio-mcp/`. `VORTEX_VSCTL` can point at a prebuilt copy instead.

Tested with Studio 0.11.0, Wine 11 (Wayland driver), Hyprland 0.57 at 2x scale.

How it behaves:

* Input goes through Wine's own input queue, so your real mouse and keyboard focus are left alone. Don't use Studio at the same moment.
* The buttons it presses (Play, Stop, Export a Copy, Import Project, Welcome tab) are at fixed positions in Studio 0.11's interface, scaled to its current zoom. A Studio update that moves them will break those tools.
* A window on a hidden workspace may not be drawn at all, so a screenshot of it fails until it is in view.
* Studio has no plugin API, so `load_open_place` is a snapshot made with Export a Copy; call it again to refresh.
* Import Project puts parts in front of the editor camera, not at their saved positions (they keep their positions relative to each other). Scripts should measure from a part, not use fixed coordinates.
* `import_into_open_place` only adds. Editing or deleting something already in an online game still has to be done in Studio.

## Install

Build it with Rust 1.89+:

```sh
cargo install --git https://github.com/willssOne/VortexStudio-MCP --branch vrtx10
```

Then register it with your MCP client. The server speaks MCP over stdio and takes no arguments.

**Claude Code**

```sh
claude mcp add vortex-studio -- /path/to/vortexstudio-mcp
```

**Claude Desktop, Cursor, Windsurf and most others** use the same JSON shape in their MCP settings:

```json
{
  "mcpServers": {
    "vortex-studio": {
      "command": "/path/to/vortexstudio-mcp"
    }
  }
}
```

On Windows the command is the full path to `vortexstudio-mcp.exe`.

## Using it

Ask your assistant things like:

* "Open `~/Games/obby.vrtx` and tell me what's in it."
* "Add a kill brick that resets players who touch it, and the server script for it."
* "Why doesn't my LocalScript run?"
* "Export the scripts to `./src` so I can edit them in VS Code." Later: "Import them back."

Instances are addressed by path from a service, like `Workspace/Tower/Floor1`, or by index like `#12` when names repeat. File paths can be absolute, start with `~`, or use Wine style `Z:\home\me\game.vrtx` when you run Studio through Wine.

### Studio and file edits

Studio keeps the project in memory. If it's open while the file tools edit a file:

1. Open the file again in Studio (`open_in_studio`) to see the changes.
2. Don't save from the old window over it.

## Limits

* Format version 10 only. Older projects need to be opened and exported again by Studio 0.11.
* The API reference marks entries that come from Roblox conventions rather than Vortex's bindings as `unverified`.
* Publishing isn't supported.

## Library

The upstream modules for format versions 4 and 5 (`vrtx`, `scene`, `sync`, `check`) are still in the library, next to `v10` and `edit`. [docs/FORMAT.md](docs/FORMAT.md) documents the old format; version 10 is described at the top of [src/v10.rs](src/v10.rs).

## License

[MIT](LICENSE), original work by xRookieFight. Vortex and Vortex Studio are proprietary software owned by their developers.
