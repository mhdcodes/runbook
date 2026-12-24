# Contributing

## Build from source

Runbook is written in Rust with [GPUI](https://www.gpui.rs), Zed's interface framework. You
need a current stable [Rust](https://rustup.rs) (it is built with 1.100), a C linker, and the
headers of the libraries it links to:

```sh
sudo apt install build-essential pkg-config libfontconfig-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
git clone https://github.com/mhdcodes/runbook.git
cd runbook
cargo run
```

That uses your own runbooks and settings. To try it apart from them:

```sh
HOME=/tmp/try XDG_CONFIG_HOME=/tmp/try/.config cargo run
```

Rust itself then needs `RUSTUP_HOME` and `CARGO_HOME` set, since it looks for its files in
`HOME` too. `source ./env.sh` sets them for a toolchain kept in `.toolchain/`, inside the
project.

| Command                                     | Description                                     |
| ------------------------------------------- | ----------------------------------------------- |
| `cargo run`                                 | Run the app in development mode                 |
| `cargo test`                                | Run the tests, against real files and real bash |
| `cargo fmt`                                 | Format (`cargo fmt --check` to check only)      |
| `cargo clippy --all-targets -- -D warnings` | Lint, failing on warnings                       |
| `scripts/package.sh [version]`              | Build the `.deb` and the AppImage into `dist/`  |

## How it fits together

[CONTEXT.md](./CONTEXT.md) defines the terms the code uses.

- `src/format` is the runbook format: parsing, and writing back without touching what didn't
  change.
- `src/storage` holds the Runbooks folder, search, settings and window state.
- `src/shell` runs one bash per runbook: the terminal, the markers around each run, stopping.
- `src/state` holds open runbooks and their autosave, runs, and what the status row says.
- `src/ui` is the interface. `workspace` has its state and actions; `sidebar`, `page`, `popups`
  and `titlebar` draw it; `editor`, `pane` and `markdown` are its big parts.
- `src/updater.rs` updates the AppImage.
- `tests/` holds the tests that use the app from outside. `tests/ui` runs the whole window off
  screen; set `RUNBOOK_SHOTS` to a folder to keep pictures of what it drew. It needs a GPU or a
  software Vulkan driver (`mesa-vulkan-drivers`).
- `packaging/` holds the launcher entry and the app icon (`icon.svg`, rendered to a 512 px
  `icon.png`).

## Safety

- A runbook path goes through `resolve_runbook_path`, which accepts only `.md` files directly
  inside the Runbooks folder.
- Rendered Markdown can't contain raw HTML, and only `http:` and `https:` links open, in the
  system browser.
- One instance runs at a time.

## Packages and releases

`scripts/package.sh` needs `dpkg-deb`, `mksquashfs` and, for the AppImage, its
[runtime](https://github.com/AppImage/type2-runtime/releases), named by `APPIMAGE_RUNTIME`. It
also writes the `latest-linux.yml` that the AppImage's update check reads.

Pushing a tag like `v1.2.0` builds both packages with that version and publishes them as a
GitHub release. They run on systems with the build machine's C library or a newer one, so the
workflow builds on the oldest Ubuntu to support, 24.04.

## Website

`website` is the landing page at [runbook.mhd.codes](https://runbook.mhd.codes): plain HTML
styled with [Tailwind](https://tailwindcss.com). Its stylesheet, `tailwind.css`, is built from
`style.css` and the classes in `index.html` and `404.html`, and is committed so the page needs
no build step to serve. After changing any of them, rebuild it:

```sh
npx tailwindcss@3.4.17 -c website/tailwind.config.js -i website/style.css -o website/tailwind.css --minify
```

Tailwind only includes the classes it finds in those pages, so a new class shows up unstyled
until you rebuild.

The download buttons link to `releases/latest/download/runbook-amd64.deb` and
`…/runbook-x86_64.AppImage`, which GitHub redirects to the newest release. The file
names have no version, so these links never change.
