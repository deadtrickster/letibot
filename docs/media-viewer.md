# R669: models and video in the TUI — the route letibot took

What the head calls to show an `.stl`/`.obj`/`.3mf` attachment or tool result as an interactive
card, and a video (`.mp4`/`.webm`/`.mkv`) in its viewer. The rano side is
`rano::term::canvas` and `rano::media` at rano `f36545db4e` (the revision that carries
`docs/integration/letibot-media.md`); this file records where letibot's current renderer did not
match that plan and what was chosen instead. Nothing from rano is vendor-copied into letibot.

## The route

- **The dependency.** `rano` is bumped to `f36545db4e` in every crate that links it (`bridge`,
  `code`, `harnessd`, `plugins-rano`, `tui`, `ui`). `letibot-tui` adds `zip` (already in the
  workspace lock through candle) only for 3MF.
- **The canvas.** A transcript card owns a `rano::term::canvas::Canvas` with
  `Anchor::Placeholders` (at most `IMAGE_MAX_ROWS` = 30 rows, the same `image_box(width)` half-width
  box pictures use, `rows = (cols/3).clamp(6, 16)`). The frame draws `canvas.lines()` (placeholder
  rows, inset two columns) plus the two status lines, and the clock presents the picture with
  `Canvas::present(proto)`. The popup viewer owns a second canvas at its own image id with
  `Anchor::AtCursor`, laid out to the popup body and presented with `Canvas::present_at`, so the
  card's picture is not disturbed when the viewer closes.
- **tmux.** Every present and delete goes through `Proto::wrap_stream`, which is one DCS wrapper
  per kitty sequence; rano's `graphics::transmit` chunks base64 at 4096 bytes, deflates with
  `o=z` by default and `Canvas::present_at` keeps its cursor move inside the same wrapped stream.
  No DCS approaches the ~1 MiB buffer tmux drops, and the same code path is used in and out of
  tmux (R660/R661's one-presentation rule).
- **The popup viewer.** One `App::media_viewer` (`MediaViewer`) holds the model or player while a
  `PopupBody::Media { key }` popup is open. Key and mouse events are routed raw in `App::route`
  while that popup is up (the head's `key_of` map drops modified mouse reports, and the model
  viewer wants shift/right/middle drag and the wheel). `s`/space/arrows/etc are the viewers' own
  (`rano::media::stlview` and `rano::media::video`); `q`/Esc/ctrl-c close. A video click on the
  popup's bottom edge seeks by `Player::seek_fraction`.
- **The clock and the poll.** Cards load, lay out, render and present in `App::clock`
  (`pump_media`), never on the frame. `App::media_wait` hands the head's read loop the decoder's
  `wake_fd` and `Player::timeout` (or the model's spin deadline); `head.rs::read_routed` polls the
  terminal and that descriptor together so frames land without a key and without a busy loop.
- **Fallback.** Where the terminal has no kitty graphics (`Proto::None`, iTerm2), or a source
  cannot be read/parsed, the card is one line: `▣ name.stl · stl · 2 KiB · 12 facets ·
  2.0 x 2.0 x 2.0 mm` or `▶ clip.mp4 · 42 KiB · 0:01`. The `read` tool still returns the file's
  payload text as it did; the card is added under the row.

## Where the doc's plan needed changing

1. **Attachments have no bytes part to hand the viewer.** The daemon stores an attached file as
   `UserPart::FileRef { path, sha256 }` (plus inline text for a text file); there is no
   `Image`/`Document`-style byte part for a model or a video, and adding a new `UserPart` would be a
   wire and store change. The chosen route: the head routes a `FileRef` whose name ends
   `.stl`/`.obj`/`.3mf`/`.mp4`/`.m4v`/`.webm`/`.mkv` to a card and reads the path at load time
   (models only; a video is handed to ffmpeg by path and its bytes stay on disk). For a name that
   says nothing - no extension at all - the head sniffs the bytes (`App::media_seen` caches what
   each path's bytes said, up to 16 MiB whole or 4 KiB for a signature); a name with any other
   extension answers for the file, so a `.go` or `.md` source file is never read as a mesh because
   one of its lines happens to start `f ` (2026-12-29: `server.go` was sniffed as an OBJ and its
   chip printed `the OBJ has no faces`). The OBJ guess reads the file as a whole: three-or-four
   number `v` lines, `f` lines of vertex refs, and nine lines in ten that are OBJ statements.
   A card also records whether a name or a mime *claimed* the media: a guess off the bytes that
   fails to load is an ordinary file chip (name and size, no glyph, no parser's words), while a
   claimed `.obj` that will not parse still says why.
2. **Tool results name files by their call target, not a new media type.**
   `TranscriptItem::ToolResult::media` feeds `media_in_order` and every provider's multimodal
   request; putting a model or a video there would send megabytes of non-image bytes to the model.
   So a tool result is a card when its round's display target ends in a media extension (or a
   future media mime `model/*`/`video/*` arrives, handled through its `data_ref` without touching
   `media_in_order`). `read model.stl` therefore gets the card under the tool row while its
   payload remains the text the model saw.
3. **rano parses STL only; `.obj` and `.3mf` are parsed in letibot into rano's `Mesh`.**
   `StlViewer::new(name, Mesh)` takes any triangle mesh, so letibot adds a small Wavefront OBJ
   parser (`v`/`f`, negative and `n/t` indices, fan triangulation, winding normals) and a 3MF
   reader (zip entry `3D/3dmodel.model`, a tag scan for `<vertex>`/`<triangle>`, the model `unit`
   scaled to millimetres). Neither copies rano code and both hand rano the same `Mesh` the STL
   parser produces. Limitation: 3MF build-item/component transforms are not applied; the vertices
   as written are drawn.
4. **The card is a still, the viewer is the moving picture.** The doc puts video in the popup
   only. Letibot draws the first decoded frame as the card (paused, no sound; the player is
   started, ticked once and paused) and opens the full `Player` in the popup on a click or Enter,
   which is what "renders in place like a picture" asks for. The model card is rendered once at a
   three-quarter orbit, as the doc suggests, and the popup starts at the same three-quarter view.
5. **The cell size and size cap.** `Canvas::layout` takes `App::cell_px(Some(..))` from the same
   `CSI 16 t` report and `TIOCGWINSZ` fallback the picture viewer uses, so the card is laid out at
   the terminal's real cell; `card_box` keeps the region at most 16 rows.

## Files

- `crates/tui/src/app/media.rs` — detection, sources, `MediaCards`/`MediaCard`, OBJ/3MF parsers,
  card and viewer pumping, raw viewer events, `media_wait`/`media_busy`.
- `crates/tui/src/ui/transcript/media.rs` — the card rows in a transcript row (placeholders +
  status, or the one-line chip) and its recorded `Where`.
- `crates/tui/src/app/mod.rs`, `ui/screen.rs`, `ui/transcript/{window,user,tool_result,item}.rs`,
  `app/{scroll,events,hits,pointer,pictures,diff_popup,editor}.rs`,
  `app/keys/{mod,mouse}.rs`, `ui/diff_popup.rs`, `head.rs` — the wiring.
- `crates/tui/src/app/tests/media.rs` — the tests.
- `crates/tui/Cargo.toml` (+ workspace `Cargo.lock`) — rano `f36545db4e`, `zip`.

## Tests

`cargo test -p letibot-tui --lib app::tests::media`:

- `an_stl_attachment_is_routed_to_a_model_card` — kitty placeholders, status lines, present upload.
- `obj_and_3mf_attachments_reach_the_same_card` — both local parsers reach rano's viewer (12 facets,
  2 × 2 × 2 mm).
- `a_tool_result_that_read_a_model_gets_a_card` — `read` round target routing.
- `an_unnamed_stl_is_routed_by_its_bytes` — byte sniffing of a file with no extension.
- `the_obj_guess_reads_the_whole_file_not_one_line_of_it` — a `v `/`f ` pair inside source text is
  not a mesh; a real OBJ with no name is, and a `.go`/`.md` name is never sniffed.
- `a_read_round_over_a_source_file_is_never_a_model_card` and
  `a_source_attachment_is_never_sniffed_as_a_model` — the tool-result and `FileRef` routes are both
  gated by the name.
- `an_unnamed_obj_is_routed_by_its_bytes` — the strict OBJ guess still takes a real OBJ.
- `a_broken_obj_that_claims_its_name_shows_the_parser_error` — a claimed `.obj` owns its failure.
- `a_failed_byte_guess_is_an_ordinary_file_chip` — a guess that will not parse shows name and size
  only, with no model glyph and none of the parser's words.
- `the_chip_fallback_names_the_model_and_its_box` — `Proto::None`: one line, no placeholder, no
  upload.
- `a_video_attachment_is_routed_to_a_video_chip` — video routing and chip.
- `tmux_wrapping_keeps_every_dcs_under_a_megabyte` and `the_stl_card_upload_is_wrapped_for_tmux` —
  one DCS per kitty sequence, every DCS under 1 MiB, no bare kitty sequence outside a wrapper.
- `the_stl_card_render_is_a_snapshot` — fixed 480×320 cube render, FNV snapshot of the pixels.
- `the_model_viewer_opens_on_the_card_and_takes_its_keys` — click opens the popup, arrow turns the
  model (a new present at the cursor), `q` closes.
- `a_video_plays_in_the_viewer` — generates a 1-second `testsrc` clip with ffmpeg in the test setup
  and plays it; skips loudly through `apparatus::present` where ffmpeg/ffprobe are absent.

## Manual check

With the binary rebuilt (`cargo build --release`, then `~/bin/letibot`):

- **STL card + viewer.** Put a cube somewhere, e.g.
  `printf 'solid c\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 2 0 0\nvertex 0 2 0\nendloop\nendfacet\nendsolid c\n' > /tmp/cube.stl`.
  In the TUI composer, paste the path (a bracketed paste or a file dragged into the terminal makes
  a chip) and send it, or ask the model to `read /tmp/cube.stl`. A `▣ /tmp/cube.stl · stl · … ·
  1 facets · 2.0 x 2.0 x 0.0 mm` card draws with placeholders in kitty (or Ghostty/WezTerm + tmux
  with `allow-passthrough on`). Click the card (or Enter over the newest card) for the viewer:
  drag to orbit, shift/right-drag to pan, wheel to zoom, space to spin, `r` reset, `c` cull,
  `q`/Esc close.
- **Chip fallback.** Run the same in a terminal that does not speak the kitty protocol
  (`TERM=xterm-256color letibot`), or with `LETIBOT_TERM_FEATURES=-images letibot`: the card is
  the one line with the name, size and bounding box (duration for a video).
- **Video.** Generate a clip on a machine with ffmpeg
  (`ffmpeg -f lavfi -i testsrc=duration=1:size=160x120:rate=10 -pix_fmt yuv420p /tmp/clip.mp4`),
  attach `/tmp/clip.mp4` or `read` it. The card shows its first frame; click it to open the player:
  space play/pause, left/right 5 s, shift-left/right and up/down 30 s, Home/0, End, `.`/`f` one
  frame, `+`/`-` speed, `m` mute, `q`/Esc close, click the bottom row to seek. Needs `ffmpeg` and
  `ffprobe` on `PATH`; without them the card is the one-line chip with the reason.
- **OBJ/3MF.** Paste the path of an `.obj` or `.3mf` cube and check the card's `▣ name ·
  obj|3mf · … · 12 facets · 2.0 x 2.0 x 2.0 mm`.
