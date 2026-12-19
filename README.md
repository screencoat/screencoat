<p align="center">
  <img src="assets/snapit-icon.png" width="128" alt="SnapIt">
</p>

<h1 align="center">SnapIt</h1>

<p align="center">
  <a href="https://github.com/screencoat/screencoat/releases/latest"><img src="https://img.shields.io/github/v/release/screencoat/screencoat?sort=semver" alt="Release"></a>
</p>

<p align="center"><sub>A fork of <a href="https://github.com/jarven97/snapit">jarven97/snapit</a>, the original SnapIt.</sub></p>

SnapIt is a native screenshot tool for macOS and Windows, written in Rust with [gpui-kit](https://github.com/longbridge/gpui-kit) (Zed's GPUI) — no Electron, no WebView. It lives in the tray with no main window or launcher: a global shortcut freezes every display, and the overlay lets you copy, save, pin, recognize text or record a GIF / APNG / MP4 from the selection.

<p align="center">
  <img src="assets/screenshots/en/capture.png" width="820" alt="SnapIt selection overlay and toolbar">
</p>
<p align="center"><sub>Selection overlay and toolbar · all demo data in the previews below is fictional</sub></p>

## Features

- **Multi-monitor region capture**: the whole desktop freezes and each display gets a fullscreen overlay. Drag a region, or hover a window / UI element and click to snap to it.
- **Multiple regions and quick keys**: `F` selects the whole current display, `C` copies the color under the cursor (`#RRGGBB`). Hold `Shift` to collect: click or drag to add regions, click a selected region to remove it. Releasing `Shift` combines same-display regions into one selection that can be annotated; copy / save / pin use the combined image with each region at its original on-screen position and the rest transparent in PNG.
- **Window and element snapping**: highlight the window under the cursor; with element snapping on, the smallest control is highlighted and the wheel moves up through its containers.
- **Annotations & free crop**: rectangle, arrow, line, pen, highlighter, mosaic, text and numbered steps, with a color picker (6 preset colors or any other color) and a size slider per tool; `⌘Z` / `Ctrl+Z` to undo, plus one-click clear. Press `E` or click Crop in the overlay toolbar to open the crop & edit window for 2D free cropping, further annotation and zoom before Copy / Save / Pin / OCR (preserving HDR, with or without annotations).
- **Watermarks**: design multi-element stamps in a dedicated three-pane designer window combining multi-line text (with `{date}` / `{time}` / `{datetime}` / `{year}` variables, bold, drop shadow, outline stroke and pill background) and multiple PNG / JPEG images (with rounded corners). Drag, corner-resize, top-handle rotate (`Shift` snaps 15°), align with snap guides, undo/redo, drop files or paste clipboard images directly over a theme-following transparent checkerboard, or start from 5 built-in starters. Settings offers one watermark dropdown per output (Screenshots / Animations / Videos, including "Don't use"); the Manage button at the page header's right edge opens the designer, whose top template bar switches, creates, duplicates, renames and deletes templates. Watermarks are off by default (all outputs set to "Don't use"); OCR always recognizes the clean image without annotations or watermarks.
- **Copy and save**: copy as PNG; save as PNG or JPEG (with adjustable JPG quality), or change the extension in the save dialog.
- **HDR capture**: when the display is in HDR and the frame actually exceeds SDR white, Save, Copy and the history original keep the same 16-bit PNG tagged with cICP (BT.2020 / PQ). Annotations and watermarks on a single-region capture are composited in linear HDR and preserve HDR; selection previews, pins, OCR, GIF and history thumbnails use SDR. Cross-display multi-region stitching remains 8-bit, and JPEG does not carry HDR. With HDR recording enabled and supported, MP4 is encoded as HDR10 (HEVC Main 10, PQ / BT.2020), and watermarks never silently downgrade it; only an unavailable encoder falls back to SDR / H.264 with the watermark retained. macOS HDR stills need 15+ on Apple Silicon and use ScreenCaptureKit's native HDR screenshot API; HDR recording also needs 15+ on Apple Silicon. Windows needs an HDR-enabled display.
- **Draw on screen**: annotate the live desktop without taking a screenshot, for example during a stream or a screen share. One shortcut switches between drawing and click-through, so strokes stay on screen while you keep working in other apps; a laser pointer fades by itself. The strokes show up in OBS Display Capture, in SnapIt's own recordings and in screenshots.
- **Pins**: keep a capture on screen, movable, zoomable and translucent; multiple pins are supported, and tall captures automatically open as scrollable tiled pins.
- **Scrolling screenshot**: stitch manually upward or downward right after selecting a region, or use the control bar's Up / Down buttons to start or switch adaptive auto-scroll. Sustained reverse manual scrolling takes over and stops auto-scroll. The stitcher keeps textured sticky headers/footers only once (ignoring plain whitespace), detects static left/right sidebars (keeping them once at the top and seamlessly extending their background and divider below while restricting motion matching to the scrolling center), excludes scrollbar margins and aligns cleanly across overlaps. The live preview requests only its visible range instead of accumulating tiles, and all annotation tools work during capture; existing annotations stay anchored when content is prepended. Finish with Copy / Save / Pin / OCR, or press `E` to open the crop & edit window for 2D free cropping and further annotation (auto-saved to history on close). Images taller than 4096 px use striped OCR with seam deduplication; history thumbnails of images taller than 2:1 show a cropped section.
- **Text recognition**: recognizes the selection and copies the text when it can; the results panel lets you copy again, and the text is stored in history.
- **Video / animation recording (GIF and APNG)**: the overlay toolbar and tray expose separate Animation and Video actions. Animation uses the format chosen in Settings (GIF by default), with no repeated format picker at the recording entry points. GIF drops straight into a chat and uses an adaptive palette with ordered dithering to reduce banding in gradients and text edges, APNG keeps full lossless RGBA quality in a `.png` animation that loops forever, and MP4 goes through the system hardware encoder and stays small and smooth. The cursor and click effects are on by default. Settings offers 22 effects in Basic, Motion, Particles and Glow groups, including a diamond outline, corner brackets, orbiting dots, radar sweep, stardust, a micro rocket, nebula glow and a rainbow ring. Compact category tabs save vertical space, and clicking a style card plays a one-shot preview at the clicked position, hides the static thumbnail while it plays, and restores the thumbnail after 1.2 seconds without another click. Click effects require cursor capture and are drawn before duplicate-frame detection, so they still animate over a static screen. Recording captures, encodes and writes on a dedicated thread; GIF / APNG use a bounded queue sized for the physical resolution, and changed frames get a sampled prefilter before exact deduplication without reducing output pixels. Every format shows a control bar with pause / resume, cancel and stop; the shortcut, Stop or the duration limit saves the recording, while `Esc` or Cancel discards it.
- **Tray and global shortcuts**: `⌥⇧A` capture, `⌥⇧S` scrolling screenshot, `⌥⇧O` recognize text, `⌥⇧G` record an animation, `⌥⇧V` record a video, `⌥⇧D` draw on screen by default. Rebind them in settings; conflicts are reported.
- **History**: copy, save, pin, OCR and recorded GIFs / APNGs / videos are all saved automatically, pruned by item count (0 keeps everything).
- **Permission guidance**: when macOS screen recording or accessibility access is missing (at launch or when you start a capture), SnapIt opens a permissions panel that explains what each one is for and links to System Settings.
- **Small and native**: a single executable with light / dark themes that follow the system.

## How it differs

- **Tray-only**: no main window, launcher or always-open window. Settings, history and OCR results are panels opened on demand.
- **Region-only recording**: GIF / APNG / MP4 recording covers the selection; no camera, microphone or picture-in-picture.
- **Element snapping needs a system accessibility API**: available on macOS and Windows.
- **Built-in updater**: checks GitHub Releases after launch (can be disabled in Settings) and on demand from the tray's **Check for Updates…** item or the app menu; pre-releases are included, and every download is verified against SHA-256. Windows installs and restarts; macOS asks for a download folder, saves the verified DMG there and reveals it in Finder — drag it into Applications.
- **Windows has an installer**: `setup.exe` installs to `Program Files` with an uninstall entry and is also used for in-app updates; macOS uses DMG / zip.

## Download and install

Download the file for your platform from [GitHub Releases](https://github.com/screencoat/screencoat/releases/latest) (`<version>` is the version number):

| Platform | File |
| --- | --- |
| macOS Apple silicon | `SnapIt-<version>-macos-aarch64.dmg` or `.zip` |
| macOS Intel | `SnapIt-<version>-macos-x86_64.dmg` or `.zip` |
| Windows x64 | `SnapIt-<version>-windows-x86_64-setup.exe` |
| Windows ARM64 | `SnapIt-<version>-windows-aarch64-setup.exe` |

Each release also includes `SHA256SUMS.txt` with the checksums of all files and an update manifest, `latest.json`. SnapIt checks it after launch (pre-releases included) and on demand from the tray menu or the app menu. Settings → General → Updates turns the check after launch off. A manual first install on macOS still needs the Gatekeeper step described below.

### macOS

- Requires macOS 13 or later.
- Release builds are ad-hoc signed and not notarized by Apple by default. On first launch, **right-click the app in Applications → Open**; or run:

  ```sh
  xattr -dr com.apple.quarantine "/Applications/SnapIt.app"
  ```

- **Move the app to Applications before running it**, otherwise Screen Recording permission and notifications attach to the terminal or IDE instead.
- Before the first capture, enable **SnapIt** in **System Settings → Privacy & Security → Screen & System Audio Recording**. Element snapping also needs **Accessibility**. After granting Screen Recording you may need to restart SnapIt.
- When running `cargo run -p snapit` from a terminal or IDE, the permissions belong to that terminal / IDE (Terminal, iTerm, Cursor, …), not to SnapIt.

### Windows

- Run `SnapIt-<version>-windows-<arch>-setup.exe`; it installs to `Program Files\SnapIt` (administrator required), creates a Start Menu shortcut and offers an optional desktop shortcut. The install directory can be changed in the wizard and is reused on the next install.
- In-app updates download and run the newer `setup.exe` silently (administrator permission required); running it manually over the installed version works too. Configuration and history are preserved. If SnapIt is running, interactive setup and the uninstaller ask first; an in-app silent update closes it outright — configuration and history are written immediately.
- The executable is not code-signed, so SmartScreen may show “Windows protected your PC” — choose **More info → Run anyway**.
- Capture and element snapping need no extra permission; element snapping uses the Windows accessibility API.
- Uninstall from Settings → Apps → Installed apps → SnapIt, or run `Program Files\SnapIt\uninstall.exe`. Configuration and history are left in place.

## Usage

### Tray and global shortcuts

On launch SnapIt only shows a tray icon (the menu bar on macOS). The tray menu contains Screenshot, Scrolling Screenshot, Record Animation, Record Video, Recognize Text, Draw on Screen, Pin Last Capture, History, Settings, Check for Updates… and Quit SnapIt. The animation format is configured in Settings and defaults to GIF. Closing settings, history, OCR results, a pin or the overlay never quits the app. On macOS there is normally no Dock icon. It appears only while a panel (settings, history, OCR, permissions or update), a crop & edit window or the watermark designer is open.

Default global shortcuts:

| Action | Default shortcut |
| --- | --- |
| Capture region | `⌥⇧A` (`Alt+Shift+A` on Windows) |
| Scrolling screenshot | `⌥⇧S` (`Alt+Shift+S`) |
| Recognize text | `⌥⇧O` (`Alt+Shift+O`) |
| Record animation | `⌥⇧G` (`Alt+Shift+G`) |
| Record video | `⌥⇧V` (`Alt+Shift+V`) |
| Draw on screen | `⌥⇧D` (`Alt+Shift+D`) |

Rebind them in **Settings → Shortcuts** by clicking and pressing a new combination; `Esc` aborts the rebinding and `Backspace` / `⌫` clears (disables) a binding. Unsupported combinations, conflicts with another action and shortcuts the system refuses to register are reported. While recording or capturing a scrolling screenshot, any global shortcut except Draw on Screen finishes the current task (scrolling capture completes and copies). The shortcut's own action then runs once the task is done; during a scrolling capture, the scrolling screenshot shortcut only finishes it. The Draw on Screen shortcut never stops anything: it only starts drawing or switches its mode.

Only one SnapIt process runs per data directory, so the tray icon and global hotkeys are never duplicated. A second launch without flags simply exits. A launch with `--capture` / `--settings` / `--history` / `--draw` forwards the request to the running instance through a file in `snapit.requests/` in the data directory. The running instance executes it within about 50 ms, so no request is silently dropped. The login item's `--background` launch has no request and does not open another window.

### Capturing

1. Press the capture shortcut, or choose Screenshot in the tray. Every display freezes immediately and an overlay opens on each monitor.
2. Drag to select a region; after releasing, drag the edges or handles to resize.
3. Press `Enter` or double-click inside the selection to copy, or use a toolbar button. `Esc` or right-click cancels; with a selection active, right-click clears the selection first.
4. `⌘C` / `Ctrl+C` copies, `⌘S` / `Ctrl+S` saves. SnapIt copies a PNG. On Windows it also provides a standard bitmap for apps that need it and for [Win+V clipboard history](https://support.microsoft.com/en-us/windows/apps/using-the-clipboard) (4 MB per item). Transparent screenshots also carry an alpha channel in the Windows bitmap. Disk-backed captures are copied as temporary PNG file references that survive deletion of the history entry. SnapIt releases the temporary file when it replaces the clipboard contents. If you start another copy from a capture, pin, editor or history window, the latest request takes precedence. If another app changes the clipboard while SnapIt prepares an image or recognizes text, SnapIt skips the pending copy. The editor and history window confirm image copies after the clipboard write finishes.
5. `F` selects the whole current display; `C` copies the color under the cursor (`#RRGGBB`, also shown in the magnifier).
6. Hold `Shift` to enter multi-select: click windows / elements or drag to add regions, click a selected region to remove it. Releasing `Shift` combines same-display regions into one selection that can be annotated, copied, saved and pinned: each region keeps its original on-screen position and the rest is transparent in PNG. A combined selection cannot be resized and does not support recording; hold `Shift` again to restore the separate regions for further edits. Regions on different displays are stitched top to bottom and stay separate (no annotations or recording).

<p align="center">
  <img src="assets/screenshots/en/multi-region.png" width="820" alt="Shift multi-region selection">
</p>
<p align="center"><sub>Hold Shift to collect regions one by one, then release to combine them</sub></p>

The save dialog suggests `SnapIt <date> <time>.<extension>`, and the directory is, in order: the configured save directory → `~/Pictures` → `~/Desktop` → the home directory. Image format and JPG quality live in **Settings → Capture**; changing the extension to `.jpg` / `.jpeg` in the dialog saves as JPEG.

With no selection, hovering highlights the window under the cursor; with element snapping, the smallest control is highlighted, the wheel moves outward to containers and reverses back. Clicking the highlight selects it.

### Scrolling screenshot

1. Press the scrolling screenshot shortcut (`⌥⇧S` / `Alt+Shift+S` by default), choose **Scrolling Screenshot** in the tray, or click the scroll capture button on the selection overlay toolbar (single-display, single-region selections only).
2. The overlay immediately switches to a click-through live border while opening a compact floating control bar and a live long-image preview (the bar turns it on and off). Scroll manually with the mouse wheel or trackpad in either direction, or click the control bar's Up / Down buttons to auto-scroll in that direction. While auto-scroll is active, click the other direction to switch; `Space` toggles the current direction. Sustained reverse manual scrolling takes over and stops auto-scroll, as does reaching the current boundary. There is no fixed pixel-height limit.
3. The stitcher ignores scrollbar margins, automatically keeps textured sticky headers and footers only once (never misclassifying blank whitespace), and cuts seams near the middle of overlap bands. If you scroll too fast or hit a blank low-texture stretch, the live outline switches to a warning color, prompts you to slow down and pauses stitching until you scroll back into overlap.
4. Choose **Annotate in the scrolling region** to pause scrolling and draw directly in the real selection with rectangle, arrow, line, pen, highlighter, mosaic, text and numbered-step tools, including undo, deletion and style controls. **Done** restores the previous auto-scroll direction; a manually paused capture stays paused. Prepending content or resizing fixed bars keeps existing annotation anchors attached to their content. The live preview remains read-only. The control bar provides **Reset**, **auto-scroll direction**, **Live Preview**, and direct **Copy** (`Enter`), **Save** (`⌘S` / `Ctrl+S`), **Pin** and **OCR** actions. Press `E` (**Edit & trim**) to open the stitched image in the crop & edit window; `Esc` or Cancel discards the capture.
5. **Crop & edit window**: it loads only the visible GPU tiles, within a byte budget. To crop freely in 2D, drag the edges or corners, or draw a new rectangle. All 8 annotation tools are available. To pan, use the pan tool, hold `Space` or drag with the middle button. To zoom, use `⌘` / `Ctrl` + wheel or a pinch; the zoom button fits the image to the view. Copy / Save / Pin / OCR work directly from the window.

<p align="center">
  <img src="assets/screenshots/en/scrolling.png" width="820" alt="Live scrolling capture preview and control bar">
</p>
<p align="center"><sub>Bidirectional stitching, a live long-image preview and a floating control bar</sub></p>

<p align="center">
  <img src="assets/screenshots/en/editor.png" width="820" alt="Crop & edit window">
</p>
<p align="center"><sub>Crop & edit window: free 2D cropping, further annotation and zoom</sub></p>

### Annotations

Screenshots, scrolling capture, the editor and Draw on Screen share one toolbar. Common drawing tools stay in the same order. Mosaic appears only on captured images and Laser only in Draw on Screen. Multi-region selections hide drawing tools until the regions are combined. Recording and scrolling require a single, uncombined region.

**Drag the dotted grip on the left** to move a floating toolbar. Dragging a tool button no longer moves the bar. The editor keeps its tools in the title bar.

After selecting a region, you can use the following annotation tools.

| Tool | Notes |
| --- | --- |
| Rectangle | Line width 1–24 px |
| Arrow | Line width 1–24 px |
| Line | Straight line, width 1–24 px |
| Pen | Freehand, width 1–24 px |
| Highlighter | Wide translucent freehand stroke, 6–48 px |
| Mosaic | Real pixelation, block size 4–48 px; no color |
| Text | Click to place, then type; `Enter` confirms, `Esc` cancels; font size 10–72 px |
| Step | Places numbered circles 1, 2, 3…; size 8–40 px |

<p align="center">
  <img src="assets/screenshots/en/annotations.png" width="820" alt="Annotation tools and style">
</p>
<p align="center"><sub>Rectangle, arrow, pen, mosaic, text and step annotations, with color and line width</sub></p>

Every tool except mosaic takes a color. Every tool has a size: the line width, the font size, the step circle size or the mosaic block size. The annotation you just drew (or the one you click) stays selected: changing the color or size restyles it, and the next annotation of that tool uses the same style. The mouse wheel changes the size while you annotate (up is bigger); where the wheel scrolls (the crop & edit window, scroll annotation), use `Alt` + wheel, which works in every annotation view, Draw on Screen included. Undo and clear buttons sit on the same toolbar, which stays where you drop it. Annotations live on the frozen screenshot: copy, save and pin bake them into the image, while OCR and recording use the unannotated selection. Watermarks sit above annotations, and Copy, Save, Pin and the history original share one frozen composed result.

### Watermarks

In **Settings → Watermark**, pick a saved template for Screenshots, Animations and Videos independently; choose **Don't use** to skip an output, which is the default for all three. Click **Manage** at the right edge of the page header to open the dedicated three-pane designer. Its top template bar switches between saved templates and creates, duplicates, renames or deletes them; creating one starts from 5 built-in starters (Blank, Clean signature, Brand + timestamp, Pill badge, Diagonal tile). The toolbar adds multiple multi-line text elements (with `{date}`, `{time}`, `{datetime}` and `{year}` variables, bold, drop shadow, outline stroke and pill background) and multiple PNG / JPEG images (with corner radius cropping), plus undo / redo, duplicate, delete and alignment / distribution actions. The left pane lists layers alongside the **Whole** toggle, the center canvas uses a theme-following transparent checkerboard and supports direct dragging with 5 px sibling snap guides, corner resize handles, top rotation handle (`Shift` snaps 15°), trackpad pinch or scroll zoom, drag-and-drop image import and `⌘V` / `Ctrl+V` clipboard image paste, and the right inspector edits styling and exact coordinates. **Layout & Preview** adjusts the clickable 3×3 placement grid, tiling and spacing, and non-tiled non-centered margins can be dragged directly on that canvas. Editing is draft-only: **Save Template** writes the stamp design, while Cancel leaves the original untouched; switching templates with unsaved changes asks for confirmation first. Template names are unique and searchable, and deleting a template returns its outputs to "Don't use".

<p align="center">
  <img src="assets/screenshots/en/watermark-settings.png" width="820" alt="Watermark output settings">
</p>
<p align="center"><sub>Screenshots, animations and videos each choose a watermark template or "Don't use"</sub></p>

<p align="center">
  <img src="assets/screenshots/en/watermark-designer.png" width="820" alt="Three-pane watermark designer">
</p>
<p align="center"><sub>Three-pane watermark designer: layers, transparent canvas and style inspector</sub></p>

The **Apply To** group has one dropdown each for screenshots, animations (GIF / APNG) and videos (MP4); pick a saved template or leave it at **Don't use**, which is the default for all three.

Each output keeps its own template selection with no master switch and no shared-template concept; to temporarily disable one, set it back to **Don't use**. Template names, designer fields and output types are included in Settings search. Template edits update the active screenshot selection preview immediately. The designer's layout preview frame is always 16:9, while representative screenshot, square animation and 16:9 video canvases fit inside it without cropping; square canvases are centered with side padding. Watermarks use a new template-based configuration; old inline fields are ignored rather than migrated.

Enabled animation and video recordings bake in the watermark for their output type before encoding. The watermark is composited after the cursor / click effects and after exact duplicate-frame detection, and is rasterized only once, so a static watermark never changes deduplication or stacks on itself. HDR MP4 composites directly into linear HDR before BT.2020 / PQ Main10 conversion.

Imported images are checked for format, dimensions and file size, then copied into the app data directory's `watermarks/` folder; the config stores only the managed file name. Watermark processing stays local. History originals and pins opened from history retain the pixels captured at creation time: later settings changes do not recompose them, and copying or saving again never adds a second watermark. OCR always receives the clean SDR source.

### Text recognition

Press the OCR shortcut, choose Recognize Text in the tray, or click the recognize button in the overlay toolbar. Recognition starts as soon as the region is committed and opens a small results panel:

- SnapIt **copies the recognized text automatically** unless you start another copy in SnapIt while recognition is running.
- The panel can copy the text again; no text, a failed recognition or an unavailable backend is reported in the panel.
- Recognition reads the original selection without annotations or watermarks. If the selected watermark template is unavailable, recognition still runs and the automatic history entry is saved without the watermark. Explicit Copy, Save and Pin actions report the error.

Choose the language of the text in your captures in **Settings → Text Recognition**: automatic (English first, then Simplified Chinese and Traditional Chinese on macOS; the user-profile languages on Windows) or an explicit English, Simplified Chinese, Traditional Chinese, Japanese, Korean, French or German. The setting applies to macOS Vision and Windows.Media.Ocr; the ocrs backend only supports Latin script, so the setting does not change its results.

| Backend | Platform | Notes |
| --- | --- | --- |
| Apple Vision | macOS | Default; no models needed |
| Windows.Media.Ocr | Windows | Default; needs the matching OCR language pack, falls back to ocrs if creation fails |
| [ocrs](https://github.com/robertknight/ocrs) | Fallback | Pure Rust, Latin script only, needs downloaded models |

<p align="center">
  <img src="assets/screenshots/en/ocr.png" width="820" alt="Text recognition results panel">
</p>
<p align="center"><sub>Results panel: a result is copied automatically and can be copied again</sub></p>

### Draw on screen

Draw over the live desktop, with no screenshot involved: for a stream, a screen share, a lesson or a recording.

1. Press `⌥⇧D` / `Alt+Shift+D`, choose **Draw on Screen** in the tray, or launch `snapit --draw` (handy for a Stream Deck button). Every display gets a transparent canvas and a one-row toolbar opens at the top of the display under the pointer: the same bar as when annotating a screenshot, with the colors as swatches next to the size.
2. **Drawing** mode: the canvases take the mouse. Pick pen, highlighter, arrow, line, rectangle, text, numbered steps or the laser pointer, a color and a size on the toolbar. As in screenshot annotation, the last thing you drew stays selected until you draw something else or pick another tool: changing the color or size (also with the mouse wheel over the screen) restyles it, and the next one uses the same style.
3. Pick the **pointer**, the first tool on the toolbar (or press `Esc` on a canvas, or the same shortcut again), for **click-through** mode: the strokes stay on screen, but clicks, scrolling and the keyboard go to the apps underneath. The highlighted tool always shows which mode you are in. The shortcut switches back to the last drawing tool, and focus returns to the app you were using.
4. Strokes stay until you undo (`⌘Z` / `Ctrl+Z`, or the toolbar) or clear them; Clear can be undone too. Undo follows the order you drew across displays, and numbered steps keep counting from one display to the next. The **laser pointer** never leaves a mark: its trail fades out about two seconds after it is drawn.
5. Close the toolbar (×) or choose **Stop Drawing on Screen** in the tray to finish. The strokes are discarded.

Shapes cannot be picked or moved here, and the selection of the last one is never shown, so no handles or outlines ever end up in a stream; restyling the last stroke, undo and clear are the way to correct. Drag the left grip to move the toolbar. It remembers its place per display while SnapIt runs.

What sees the strokes:

- **OBS and other streaming apps**: use **Display Capture** (screen capture). A window capture of another app does not include windows drawn over it.
- **SnapIt recordings**: strokes are recorded, including the laser fading out; the toolbar is not. Drawing can start before or during a recording.
- **SnapIt screenshots**: what you see is what you get. Starting a capture finishes any text being typed, switches to click-through and freezes the strokes with the screen; the toolbar stays out.
- **Scrolling screenshots** keep the canvases out of the stitched page; drawing is paused (click-through) until the scroll capture ends.

Plugging in or removing a display, changing its resolution and waking from sleep switch to click-through and move the canvases to the new layout, keeping their strokes.

### Video / animation recording (GIF / APNG)

1. Press the animation or video shortcut, choose Record Animation or Record Video in the tray, or click the matching overlay toolbar button. Every animation entry uses the GIF or APNG format selected in **Settings → Recording → Animation format**, defaulting to GIF.
2. Recording starts as soon as the region is committed: an outline frames the selection (it sits just outside the captured area, so it never appears in the recording) and a control bar beside it shows the elapsed time and, when set, the duration limit. The bar has three icon-only buttons — pause / resume, cancel and stop (hover for a tooltip); it can be dragged and stays where you drop it. SnapIt's own windows never appear in the recording, so dropping it over the selection is fine; the only exception is the canvases of [Draw on screen](#draw-on-screen), whose strokes are recorded on purpose.
3. `Space` pauses or resumes: paused frames are not encoded, and the paused stretch is left out of both the file's timeline and the duration limit. Any global shortcut, the bar's stop icon (or `Enter`), or reaching the limit ends and saves the recording; the bar then shows the selected format while encoding. When a shortcut stopped it, that shortcut's action starts automatically after encoding. `Esc` or the cancel icon discards the recording outright: no file, no history entry, no clipboard write.
4. When encoding finishes, the file is saved automatically to the default save directory as `SnapIt <date> <time>.gif`, `.png` (APNG) or `.mp4`, added to history, and a notification shows the path, frame count and duration. GIF and APNG are copied as images (APNG as PNG data); MP4 is copied as a file — ready to paste right away.

<p align="center">
  <img src="assets/screenshots/en/recording.png" width="820" alt="Recording outline and control bar">
</p>
<p align="center"><sub>The outline sits outside the recorded area; the bar pauses / cancels / stops and can be dragged</sub></p>

<p align="center">
  <img src="assets/screenshots/en/recording-demo.gif" width="820" alt="GIF produced by SnapIt's recorder">
</p>
<p align="center"><sub>Recorded GIF (fictional demo content): changes inside the selection captured frame by frame</sub></p>

The animation format is configured only in **Settings → Recording → Animation format** and defaults to GIF; shortcuts, the tray and the overlay share that choice. The same page holds GIF / APNG frame rate 1–30 fps (default 12), MP4 frame rate 1–30 fps (default 30), MP4 target bitrate in Kbps, maximum duration 0–600 seconds (default 0, unlimited), cursor capture (on by default), click effects (on by default), click style (22 options in Basic, Motion, Particles and Glow groups, including multicolour fireworks, sparkles, comets and aurora effects) and HDR recording (on by default, MP4 only). Enter 0 for the MP4 target bitrate to use the automatic value; a positive integer overrides it. You can also set `animation_format`, `click_effect`, `mp4_bitrate_kbps`, `captures_cursor` and `click_effects` under `[recording]` in `config.toml`. The bitrate affects MP4 only, for both SDR / H.264 and HDR / HEVC. APNG shares GIF's frame rate but keeps lossless 8-bit RGBA pixels instead of a 256-colour palette; it loops forever and is copied as PNG image data. The two frame rates are separate because GIF / APNG are animation containers where a lower rate keeps files small, while MP4 goes through a video encoder that handles higher rates comfortably. Consecutive identical frames are dropped; click effects are drawn before that duplicate-frame detection, and timeout redraws keep them animating over a static screen. Output uses the display's physical pixels by default, matching screenshot resolution instead of automatically shrinking to logical size on Retina displays.

<p align="center">
  <img src="assets/screenshots/en/click-effects-settings.png" width="820" alt="Mouse click effect settings">
</p>
<p align="center"><sub>22 click effects grouped into Basic, Motion, Particles and Glow, with one-click previews</sub></p>

Each recording writes exactly one file, and all three formats coexist in history with a first-frame PNG thumbnail. MP4 uses the system's hardware encoder (AVFoundation on macOS, Media Foundation on Windows): HDR sessions use HEVC Main10, and an unavailable encoder or a rejected first frame automatically reopens the file as SDR / H.264, so no codec has to be installed. SDR video is explicitly tagged BT.709 and, unless a manual bitrate is set, targets 0.1 bit/pixel/frame at the physical resolution to leave room for small text and fine edges. GIF is encoded in pure Rust and plays anywhere: it shares one 256-colour palette trained on a sparse sample (with a lazily built lookup table), encodes only the rectangle that changed and leaves static areas to the previous frame. A scene whose colours drift rebuilds the palette and writes one full frame. APNG stores lossless RGBA8 frames through the existing PNG encoder, reuses GIF's dirty rectangles with no disposal or blend operation, loops forever, and patches the final frame count and its CRC into `acTL` when recording finishes. GIF and APNG stream to disk through a bounded queue of at most eight frames, so long recordings do not require keeping every frame in memory. Physical pixels cost more CPU, memory and disk space, and GIF still has a 256-colour limit; callers that need smaller output can set `max_width` explicitly. GIF and APNG keep actual pixel dimensions, including odd sizes. H.264 and HEVC need even dimensions for 4:2:0 chroma, so an MP4 can be up to one pixel narrower or shorter than the selection.

### Pins

Click Pin in the overlay toolbar, choose Pin Last Capture in the tray, or pick Pin to Screen in history. If this session has no capture yet, Pin Last Capture uses the newest image in history.

<p align="center">
  <img src="assets/screenshots/en/pin.png" width="820" alt="Always-on-top pin windows">
</p>
<p align="center"><sub>Pins stay on top, can be moved, zoomed and made translucent, several at once</sub></p>

- Drag a pin from anywhere to move it; scroll to zoom normal pins around the pointer, or scroll through tall scrollable pins (`⌘` / `Ctrl` + scroll to zoom); hold `⌥` / `Alt` while scrolling to change opacity (minimum 20%). Keyboard zoom keeps the pin's centre in place.
- Double-click or `Esc` closes it. The right-click menu copies, saves, sets opacity (100% / 80% / 60% / 40%), zooms, resets zoom or closes.
- `⌘C` / `Ctrl+C` copies, `⌘S` / `Ctrl+S` saves, `⌘=` / `⌘-` / `⌘0` (`Ctrl+=` etc. on Windows) zoom, `⌘W` / `Ctrl+W` closes.
- Pins stay on top and show no Dock icon. Images taller than the GPU texture tile height render cleanly in stacked tiles, and tall scrollable pins cap initial window height at 75% of the screen with a scrollbar. A pin from a selection covers that selection's position; one opened from history is scaled to at most 60% of the display (fit to width for tall images) and centered.

### History

Copying, saving, pinning, OCR and recording all store a copy in history (disable this in **Settings → History**). By default history keeps at most 200 entries, removing the oldest first; set **Max entries** to 0 to keep everything.

<p align="center">
  <img src="assets/screenshots/en/history.png" width="820" alt="History panel">
</p>
<p align="center"><sub>History panel with filters, thumbnails and per-entry actions</sub></p>

The history panel has **All / Screenshots / Recordings** filters at the top; the entry count and disk usage update with the selection. It can copy an image, pin it to the screen, reveal it in the file manager, delete an entry, or clear everything. **Crop** opens a screenshot in the crop & edit window. **Click a row's thumbnail or text** to open the **original file** with the system's default app — an image viewer for PNG, a viewer for GIF, a player for MP4. There is no in-app preview. Videos have no Copy Image button but do have **Copy File**, which puts the video file itself on the clipboard, ready to paste into Finder or a chat window. GIF, APNG and MP4 entries use a first-frame PNG thumbnail in the list and when pinned.

### Settings

| Page | Options |
| --- | --- |
| General | Theme (follow system / light / dark), launch at login, automatic update checks |
| Shortcuts | Global shortcuts for capture, scrolling screenshot, text recognition, animation and video recording, and drawing on screen |
| Capture | Default save directory, image format (PNG / JPEG), JPG quality, window snapping, element snapping, dim mask strength, selection drop shadow |
| Watermark | One watermark dropdown per output (including "Don't use"), Manage button and designer template bar (switch / new / duplicate / rename / delete), rotation / scale / opacity, placement / margins / tiling / spacing, image import, instant preview |
| Recording | Animation format (GIF / APNG), GIF / APNG and MP4 frame rates, MP4 target bitrate, maximum duration, cursor, click effects and style, HDR recording |
| Text Recognition | Recognition language |
| History | Enable saving, maximum entries (0 = unlimited), and a button to open the history panel |
| About | Version, repository link, config file path and Show in Folder |

<p align="center">
  <img src="assets/screenshots/en/settings.png" width="820" alt="Settings panel">
</p>
<p align="center"><sub>Settings: General, Shortcuts, Capture, Watermark, Recording, Text Recognition, History and About</sub></p>

Launch at login is registered through a LaunchAgent (macOS) or the current user's registry Run key (Windows). It passes `--background`, so the app starts in the tray.

## Keyboard shortcuts

Global shortcuts are listed above and can be changed in settings. The following work while the relevant window has focus:

| Action | macOS | Windows |
| --- | --- | --- |
| Confirm selection (copy) | <kbd>Enter</kbd> | <kbd>Enter</kbd> |
| Copy | <kbd>⌘C</kbd> | <kbd>Ctrl+C</kbd> |
| Save | <kbd>⌘S</kbd> | <kbd>Ctrl+S</kbd> |
| Select the whole current display | <kbd>F</kbd> | <kbd>F</kbd> |
| Copy the color under the cursor | <kbd>C</kbd> | <kbd>C</kbd> |
| Add a region (multi-select) | <kbd>Shift</kbd> + click / drag | <kbd>Shift</kbd> + click / drag |
| Undo annotation | <kbd>⌘Z</kbd> | <kbd>Ctrl+Z</kbd> |
| Cancel capture / close pin | <kbd>Esc</kbd> | <kbd>Esc</kbd> |
| Pause / resume while recording | <kbd>Space</kbd> | <kbd>Space</kbd> |
| Stop and save while recording | <kbd>Enter</kbd> | <kbd>Enter</kbd> |
| Discard while recording | <kbd>Esc</kbd> | <kbd>Esc</kbd> |
| Drawing on screen: undo | <kbd>⌘Z</kbd> | <kbd>Ctrl+Z</kbd> |
| Drawing on screen: switch to click-through | <kbd>Esc</kbd> | <kbd>Esc</kbd> |
| Toggle auto-scroll in the current direction | <kbd>Space</kbd> | <kbd>Space</kbd> |
| Finish scrolling capture (copy / save / edit) | <kbd>Enter</kbd> / <kbd>⌘S</kbd> / <kbd>E</kbd> | <kbd>Enter</kbd> / <kbd>Ctrl+S</kbd> / <kbd>E</kbd> |
| Cancel scrolling capture | <kbd>Esc</kbd> | <kbd>Esc</kbd> |
| Crop & edit window copy / save / undo | <kbd>⌘C</kbd> / <kbd>⌘S</kbd> / <kbd>⌘Z</kbd> | <kbd>Ctrl+C</kbd> / <kbd>Ctrl+S</kbd> / <kbd>Ctrl+Z</kbd> |
| Crop & edit window zoom in / out / 100% / close | <kbd>⌘=</kbd> / <kbd>⌘-</kbd> / <kbd>⌘0</kbd> / <kbd>Esc</kbd> | <kbd>Ctrl+=</kbd> / <kbd>Ctrl+-</kbd> / <kbd>Ctrl+0</kbd> / <kbd>Esc</kbd> |
| Close pin | <kbd>⌘W</kbd> | <kbd>Ctrl+W</kbd> |
| Pin zoom in / out / reset | <kbd>⌘=</kbd> / <kbd>⌘-</kbd> / <kbd>⌘0</kbd> | <kbd>Ctrl+=</kbd> / <kbd>Ctrl+-</kbd> / <kbd>Ctrl+0</kbd> |
| Open settings | <kbd>⌘,</kbd> | <kbd>Ctrl+,</kbd> |
| Open history | <kbd>⌘Y</kbd> | <kbd>Ctrl+Y</kbd> |
| Quit | <kbd>⌘Q</kbd> | <kbd>Ctrl+Q</kbd> |

## Permissions

- **macOS**: capturing and recording need **Screen Recording**; element snapping needs **Accessibility**. If something is missing at launch, SnapIt opens the permissions panel, which links to the relevant System Settings pane and can re-check. Screen Recording is required; Accessibility can be skipped, in which case hovering only selects whole windows. You may need to restart the app after granting Screen Recording.
- **Windows**: no extra permissions. Element snapping uses the system accessibility API; SmartScreen may block the first launch (see “Download and install”).

The permissions panel only exists on macOS. A `--background` login launch does not show it; it appears when you start a capture.

## Config and data locations

Paths come from `directories::ProjectDirs::from("dev", "SnapIt", "SnapIt")`. Setting `SNAPIT_HOME` puts config and data under one directory.

| File | macOS | Windows |
| --- | --- | --- |
| Settings `config.toml` | `~/Library/Application Support/dev.SnapIt.SnapIt/config.toml` | `%APPDATA%\SnapIt\SnapIt\config\config.toml` |
| History `history/index.json`, captures and recordings | `~/Library/Application Support/dev.SnapIt.SnapIt/history/` | `%APPDATA%\SnapIt\SnapIt\data\history\` |
| Image watermarks | `~/Library/Application Support/dev.SnapIt.SnapIt/watermarks/` | `%APPDATA%\SnapIt\SnapIt\data\watermarks\` |

The default TOML is written on first run. A corrupt config is moved to `config.toml.bak` and replaced with defaults. Settings are written back to `config.toml` as soon as they change. If `config.toml` exists but cannot be read (for example, it is not UTF-8 text or another program locks it), SnapIt uses the defaults until it restarts and does not write the file. For example, to set the MP4 target bitrate to 12 Mbps:

```toml
[recording]
mp4_bitrate_kbps = 12000
```

Omit the key or set it to `0` to use the automatic bitrate.

## Building from source

### Prerequisites

- Install [rustup](https://rustup.rs/). The toolchain is pinned in `rust-toolchain.toml` (currently 1.99.1) and is downloaded on the first build.
- This repository pulls `vendor/xcap` in as a git submodule (it carries the recording needs: region crop, frame-rate cap, timestamps, cursor options and the `OutputSize` native/logical size hint). Clone with `git clone --recursive`; an existing clone needs `git submodule update --init`.
- **macOS**: Xcode Command Line Tools (`xcode-select --install`).
- **Windows**: install the “Desktop development with C++” workload in Visual Studio Build Tools, including MSVC and the Windows SDK (gpui compiles shaders with the SDK's `fxc`, and the build script `crates/app/build.rs` uses the resource compiler to embed the icon). Building the installer also needs [NSIS](https://nsis.sourceforge.io/) (`makensis`).

### Commands

```bash
cargo check --workspace --all-targets   # type check
cargo build                             # build snapit
cargo test --workspace                  # run tests
cargo clippy --workspace --all-targets -- -D warnings   # lints; must stay warning-free
cargo run -p snapit                      # tray + global shortcuts only
cargo run -p snapit -- --capture         # start and capture immediately
cargo run -p snapit -- --settings        # open the settings window
cargo run -p snapit -- --history         # open the history window
cargo run -p snapit -- --draw            # start drawing on screen (or switch its mode)
cargo run -p snapit -- --background      # login launch (same tray-only mode)
```

Each crate also ships a command-line example:

```bash
cargo run -p snapit-capture  --example capture_once -- /tmp
cargo run -p snapit-ocr      --example ocr_image    -- path/to/image.png
cargo run -p snapit-recorder --example record_gif   -- /tmp/out.gif 3
cargo run -p snapit-recorder --example record_video -- /tmp/out.mp4 3 1280
```

### Architecture

```
crates/
├── core      # snapit-core: atomic writes and shared watermark settings
├── capture   # snapit-capture: xcap multi-monitor capture, scale conversion, crop, SDR/HDR encoding, windows/elements, watermark compositing, disk-backed images
├── recorder  # snapit-recorder: xcap capture + gif / APNG / system H.264 / HEVC Main10 encoding, duplicate-frame dedupe, duration cap
├── scroll    # snapit-scroll: bidirectional live stitcher, sticky-bar & scrollbar detection, auto-scroll injection, bounded visible preview
├── ocr       # snapit-ocr: OcrEngine trait + Vision / ocrs / Windows.Media.Ocr backends + segmented tall OCR
├── store     # snapit-store: TOML settings, history index and pruning, app directories
└── app       # snapit: gpui-kit UI, tray, global shortcuts, selection overlays, annotations, crop & edit window, watermark designer, pins, control bars
```

Main modules in `crates/app`: `controller.rs` (the global workflow), `session.rs` (frozen frames and selection), `overlay.rs` (selection UI and toolbar), `annotate.rs` (annotation model and baking), `export.rs` (the composed image that Copy, Save, Pin and history share), `scroll_bar.rs` (scrolling control bar and live preview), `image_editor.rs` (image crop and annotation editor), `watermark_editor.rs` (watermark designer), `live_annotate.rs` (drawing on screen), `native_window.rs` (platform window flags), `pin.rs`, `tiles.rs` (shared tile loading and cache), `recording_bar.rs`, `tray.rs`, `settings*`, `history*`, `hotkey.rs`, `permissions*`, `appearance.rs` and `autostart.rs`.

## macOS app bundle

`cargo run -p snapit` runs the bare `snapit` binary, so Screen Recording permission and notifications attach to Terminal / Cursor. A local bundle attaches them to **SnapIt.app** (bundle id `dev.SnapIt.SnapIt`, matching the config directory):

```bash
./scripts/bundle-macos.sh
# Uses an existing debug binary; builds with cargo build -p snapit only if needed
# Output: target/macos/SnapIt.app
# Custom binary: ./scripts/bundle-macos.sh --bin /path/to/snapit
```

1. Open `target/macos/SnapIt.app` (do not verify a bundle with `cargo run`).
2. Enable **SnapIt** in **System Settings → Privacy & Security → Screen & System Audio Recording**.
3. Notifications also belong to SnapIt.app; they are unavailable when the binary is not in an `.app`.

The script ad-hoc signs with `codesign --sign - --force --deep`; no paid certificate is required. Rebuilding changes the signature, so macOS may treat it as a new app and Screen Recording must be granted again.

## Packaging

The entry point is `./scripts/bundle.sh macos|windows|all`. If the Rust target, cross linker or NSIS is missing, Windows prints `skip:` and exits 0; the scripts **never** install cross toolchains.

```bash
./scripts/bundle.sh macos
./scripts/bundle.sh windows
./scripts/bundle.sh all
```

| Platform | Script | Output |
| --- | --- | --- |
| macOS | `scripts/bundle-macos.sh` | `target/macos/SnapIt.app` (CI passes `--target` and writes `dist/SnapIt.app`) |
| macOS installer | `scripts/package-macos.sh` | `dist/SnapIt-<version>-macos-aarch64.dmg` and `.zip` (Intel: `macos-x86_64`) |
| Windows | `scripts/bundle-windows.sh` | `dist/SnapIt-<version>-windows-x86_64-setup.exe` (ARM64: `windows-aarch64`); the `dist/windows/SnapIt/` staging directory holds `SnapIt.exe` |

The Windows installer is compiled with NSIS (`scripts/windows/snapit.nsi`) and installs to `Program Files\SnapIt` for all users. Set `MAKENSIS=/path/to/makensis` when it is not on `PATH`. Without `--target`, Windows builds with the rustc host triple (MSVC or GNU); other hosts cross-compile `x86_64-pc-windows-msvc` by default.

`dist/` is gitignored. Building a Windows (`x86_64-pc-windows-msvc`) package on macOS requires both the Rust target **and** a linker (for example `cargo-xwin`); without them the script skips.

The macOS DMG wraps the `.app` with `hdiutil` as a ULMO (lzma) image containing an Applications shortcut, plus a `ditto` zip (no create-dmg):

```bash
./scripts/bundle-macos.sh --release
./scripts/package-macos.sh
# Output: dist/SnapIt-<version>-macos-aarch64.dmg and .zip
# Intel: ./scripts/package-macos.sh --target x86_64-apple-darwin
```

Signing / notarization / stapling use the same environment variables (and GitHub Secrets names) as SwitchHostsLite: `MACOS_CERTIFICATE`, `MACOS_CERTIFICATE_PASSWORD`, `MACOS_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD`. Without them the app stays ad-hoc signed and the DMG is still produced — this is **not** a failure.

## Releasing

Merging a pull request into `main` releases it automatically ([`.github/workflows/auto-release.yml`](.github/workflows/auto-release.yml)), as long as it changes the app:

- **No release:** a pull request that only changes docs (`*.md`), CI (`.github/`) or other repository files is not released. Label a pull request `no-release` to merge it without releasing.
- **Version:** `Cargo.toml` gives the first two parts, and the run number of the release workflow gives the third. For example, `0.3.0` in `Cargo.toml` and run 17 give `0.3.17`. To move to `0.4`, change the version in `Cargo.toml` in a pull request.
- **What the workflows do:** auto-release starts the release workflow for the merge commit. The release workflow writes the version only in its own builds, and creates the tag `vX.Y.N` on that commit when it publishes. Nothing is committed to `main`.
- **Tests:** no test runs after the merge, because CI tested the pull request.
- **Releasing `main` by hand:** run **Auto release** from the Actions page.

[`.github/workflows/release.yml`](.github/workflows/release.yml) builds the four targets in parallel, one job per architecture. It runs no tests, because CI tested the code on its pull request:

- macOS arm64 and macOS Intel (`macos-latest`; Intel is cross-compiled; deployment target 13.0)
- Windows x64 and Windows ARM64 (`windows-latest`; ARM64 is cross-compiled)

Uploaded files:

| Platform | File |
| --- | --- |
| macOS Apple silicon | `SnapIt-<version>-macos-aarch64.dmg` or `.zip` |
| macOS Intel | `SnapIt-<version>-macos-x86_64.dmg` or `.zip` |
| Windows x64 | `SnapIt-<version>-windows-x86_64-setup.exe` |
| Windows ARM64 | `SnapIt-<version>-windows-aarch64-setup.exe` |

macOS and Windows are independent: each one's packages are published as soon as its architectures are built, without waiting for the other; an architecture that fails to build does not hold back the others. The first to finish creates the GitHub Release and its tag, with automatically generated notes. Each one then regenerates `SHA256SUMS.txt` and the `latest.json` update manifest from every package published so far (`scripts/release-manifest.py`; the macOS DMG adds a `macos-<arch>-dmg` key, which the app prefers). If one OS fails, re-run its jobs and its packages join the same release. Until a platform's package is there, the app's automatic update check stays quiet on that platform. The release always runs on `main`, so the release builds keep a cache from one release to the next. Run **Release** from the Actions page with the commit left empty for a dry run of the selected branch: it builds everything and keeps the packages as workflow artifacts, but publishes nothing.

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) checks pull requests only: code merged into `main` passed it. `main` accepts only a pull request whose check `CI` passed on a branch that is up to date with `main`. CI runs `cargo test --locked` and clippy on macOS and Windows in parallel, and tests the release scripts when they change; a pull request that changes only docs skips these jobs. A push to `main` that changes the dependencies only builds them again, so that pull requests restore up-to-date caches. CI uses the 1.99.1 pin from `rust-toolchain.toml`; **do not change it to `stable`**.

### Optional code signing

`release.yml` contains a commented-out Windows signing step; enable it after configuring `WINDOWS_CERTIFICATE` and `WINDOWS_CERTIFICATE_PASSWORD` to produce an Authenticode-signed executable. macOS signing / notarization activates automatically once the Apple secrets above are present. Missing signing configuration never fails the release.

## OCR models (ocrs backend)

macOS uses Vision and Windows uses Windows.Media.Ocr by default, so neither needs models. When WinRT creation fails, Windows falls back to ocrs, which needs two model files (not committed to the repository):

```bash
mkdir -p ~/.snapit/models && cd ~/.snapit/models
curl -LO https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.rten
curl -LO https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.rten
```

Model lookup order: the `SNAPIT_OCR_MODELS` environment variable → `models/` next to the executable → `~/.snapit/models`.

## Known limitations

- **Element snapping** works only on macOS and Windows, and on macOS only with Accessibility permission; it also requires window snapping to be enabled.
- **Recording** (GIF / APNG / MP4) covers the selection only and has no audio; the default limit is 0 (unlimited) and the maximum is 600 seconds. Recording entries in history use a first-frame PNG thumbnail and are pinned as that still image; videos open in the system player rather than inside the app. APNG support depends on the app receiving the PNG image data.
- **Recording bar and cursor**: SnapIt's own windows (the selection outline and the bar) are always left out of the recording — through ScreenCaptureKit on macOS and display affinity on Windows — so the bar can sit anywhere. Only the Draw on Screen canvases are recorded. ScreenCaptureKit supplies the macOS cursor; because DXGI does not, Windows composites the current system cursor in SnapIt. Click detection polls the current mouse state and needs no global input hook or extra macOS permission.
- **Drawing on screen**: OBS sees the strokes through Display Capture only. On macOS the toolbar is kept out of SnapIt's own captures, but other capture apps may still show it. Strokes are discarded when drawing stops.
- **Copying a video file**: SnapIt writes a file reference (pasteable in Finder, Explorer and chat apps). If the system refuses it, SnapIt copies the path as text and says so.
- **OCR**: the ocrs backend is Latin-only; the language setting only affects Vision and Windows.Media.Ocr.
- **Auto-updates**: macOS asks for a download folder, saves the DMG there and reveals it in Finder; installing it (drag into `/Applications`) is left to you, because an app cannot reliably replace itself while running. A development build run from `target/debug` cannot update itself. Windows updates run `setup.exe` elevated and restart afterwards.
- **Watermarks and HDR boundaries**: image watermarks accept PNG / JPEG only and are always treated as sRGB sources composited into linear HDR; ordinary images are not promoted to true HDR assets. Single-region HDR captures support annotations and watermarks. Cross-display multi-region stitching and JPEG remain 8-bit. Watermark, annotation or HDR encoding failures are reported instead of silently omitting the watermark or dropping HDR.
- **Multiple regions and cross-display stitching**: all displays freeze together. Hold `Shift` to add or remove regions, release it to finish the collection, then use the toolbar to export. Regions on one display are composed at their relative on-screen positions over a transparent canvas and support annotation, but not resizing, region recording or scrolling screenshot. Regions on different displays remain separate and are exported in selection order, stitched top to bottom; annotation, resizing, region recording and scrolling screenshot are unavailable for this collection.
- **Scrolling screenshot**: synthetic auto-scroll on macOS requires Accessibility permission; without it, manual scrolling still works right away without blocking (enabling Auto-Scroll opens Accessibility guidance). Extreme large blank areas or very fast jumps pause stitching with a warning outline and recover once you scroll back into overlap. There is no fixed pixel-height limit: the canvas uses disk paging and a bounded cache. Exports are always SDR.

## Credits and license

- The UI is built on [gpui](https://www.gpui.rs/) and [gpui-kit](https://github.com/longbridge/gpui-kit) (pinned to `0.11.0`, which tracks GPUI `gpui-pre` 0.3.14), both Apache-2.0.
- Capture uses [xcap](https://github.com/nashaofu/xcap); recording uses the [SnapIt fork](https://github.com/screencoat/xcap) (from [jarven97/xcap](https://github.com/jarven97/xcap)) pulled in as a submodule (ScreenCaptureKit on macOS, plus region capture, frame-rate cap, timestamps, cursor, own-window exclusion and `OutputSize` hints). GIF encoding uses [gif](https://github.com/image-rs/image-gif) with [color_quant](https://crates.io/crates/color_quant) for a shared palette, table-driven quantization and dirty-rectangle frames; APNG reuses the PNG dependency for lossless RGBA8 animation. SnapIt requests `OutputSize::Native` physical pixels by default; callers that need lower encoding cost can explicitly choose logical size or the integer box-mean CPU downscale instead of a general resize filter. MP4 goes through the system hardware encoder on macOS and Windows (AVFoundation / Media Foundation).
- Pure-Rust OCR uses [ocrs](https://github.com/robertknight/ocrs).
- Annotation baking uses [tiny-skia](https://github.com/RazrFalcon/tiny-skia); text bitmaps use [fontdue](https://github.com/mooman219/fontdue).
- The tray, global shortcuts and launch at login use [tray-icon](https://github.com/tauri-apps/tray-icon), [global-hotkey](https://github.com/tauri-apps/global-hotkey) and [auto-launch](https://github.com/zzzgydi/auto-launch).
- UI icons come from [Lucide](https://lucide.dev/) (ISC); the app icon and menu bar template live in `assets/`.

SnapIt is released under the [Apache-2.0 license](LICENSE).
