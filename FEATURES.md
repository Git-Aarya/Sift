# Sift: what it will do

Status on 28 December 2026.

- [x] A ticked box works in the window today.
- [ ] An empty box is planned or being built.

★ marks my own additions. Tell me if there's one you don't want, or something that's missing.

Many empty boxes are closer than they look: the parts that copy and delete files, handle archives, search the drives and talk to cloud accounts are already written and tested. They still have to be connected to the window. The cloud part has only been tested against stand-in servers on this PC so far, never with a real account.

## Speed and memory

- [x] Opens in about 0.12 seconds
- [x] Uses about 4 MB of memory with a folder of 4,900 files open, and no processor time while idle
- [x] No graphics driver, browser engine or background service needed
- [x] Heavy work (copying, converting, previews) runs in separate small processes that close when they're done, so their memory is given back and a crash can't take the window down
- [x] Search across the whole drive in a few hundredths of a second (the search engine took 9–40 ms with 1.5 million files here)

These numbers were measured on this PC. They will go up a little as more features are added.

## Getting around

- [x] Tabs: open, close, reopen, duplicate, drag to reorder
- [x] Two folders side by side in one tab (dual pane)
- [x] Columns view: each folder opens in the next column, as in macOS Finder (Miller columns)
- [x] Clickable address bar that you can also type in, with suggestions
- [x] Back, forward and up, returning to where you had scrolled
- [x] Sidebar with pinned folders, drives, synced cloud folders and Linux (WSL) folders ★
- [x] Folders update by themselves when files change
- [x] Tabs and window position come back the next time you open it
- [x] Home page with pinned folders, drives and recent files
- [ ] Workspaces: save a set of tabs under a name and open them all again
- [ ] Network folders and shared computers
- [x] Recycle Bin inside the app, with restore

## Keyboard

Everything will work without a mouse. These are the defaults, and every one can be changed.

| Keys | What they do |
|---|---|
| Tap Alt | Shows a letter on everything you can click; type it to "click" |
| Tab, Ctrl+0 | Move between the files and the sidebar |
| Ctrl+K | Search files, folders, settings and commands |
| Ctrl+L | Type an address |
| Ctrl+F | Search in this folder |
| Space | Quick Look |
| Ctrl+T, Ctrl+W, Ctrl+Shift+T | New tab, close tab, reopen tab |
| Ctrl+\\, Ctrl+. | Split the view, switch sides |
| Ctrl+M, Ctrl+Shift+M | Move or copy to a folder you pick, with search |
| F7, F8 | Copy or move to the other side |
| F2, Shift+F2 | Rename one, rename many |
| Ctrl+Shift+N, Ctrl+Alt+N | New folder, new file |
| Ctrl+G | New folder with the selected files in it |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Ctrl+Shift+C | Copy the path |
| Ctrl+Shift+X, Ctrl+E | Compress to ZIP, extract here |
| Ctrl+Shift+E | Convert to another type |
| Ctrl+J, Ctrl+B | Tag, add to the shelf |
| Ctrl+U | See what's taking up space |
| Ctrl+\`, F9 | Terminal here, open in your code editor |
| Ctrl+1, 2, 3, 4 | Details, tiles, grid, columns |
| Ctrl+Shift+K, Ctrl+, | Next theme, settings |
| F1 | List of all shortcuts |

- [x] Shortcuts for moving around, tabs, views and selecting
- [ ] Shortcuts for everything else
- [x] Letters on everything when you tap Alt
- [ ] A page for changing shortcuts

## Viewing files

- [x] Details, tiles and grid, remembered for each folder, and columns
- [x] Sort and group by name, date, type or size
- [x] Choose and resize columns
- [x] Start typing to filter the folder
- [x] Thumbnails for pictures, videos and documents
- [x] Quick Look with Space: pictures, PDFs, Word and Excel files, code with colours, archives, fonts and more
- [x] Preview pane with details such as size, camera and length, at the right or below
- [x] Log files keep scrolling in the preview while a program writes to them
- [ ] Folder sizes shown next to each folder
- [ ] Git status next to files in a repository ★

## Working with files

- [x] Copy, move, rename, delete, drag and drop, and new files and folders
- [x] "Move to…" and "Copy to…" on the right-click menu: a box with search, your last folders on top, and you can make a new folder right there
- [x] Undo and redo for all of these
- [ ] Copying shows speed and time left, and can be paused ★
- [x] When a file already exists: compare both, then replace, skip or keep both
- [ ] Asks for administrator rights only when a file needs them ★
- [ ] Rename many at once: patterns (regex), numbering, dates and photo details, with a live preview
- [ ] Paste a screenshot, picture or text and it becomes a file
- [ ] The shelf: collect files from several folders, then move, copy or zip them together
- [ ] Run your own scripts (PowerShell, Python or others) on the selected files
- [ ] Open a terminal in the current folder
- [ ] Windows' own right-click menu, including entries added by other programs
- [ ] Copy a path in several styles: quoted, forward slashes, Linux ★
- [ ] "What's using this?" shows the program that locks a file and offers to close it
- [ ] Checksums (MD5, SHA-1, SHA-256, SHA-512), with a box to paste the expected one
- [ ] Compare two text files or two folders side by side, and copy missing files across
- [ ] Quick Share: send files to a phone over Wi-Fi by scanning a QR code, with a private link that expires

## Archives

- [ ] Create ZIP, 7z, TAR, TAR.GZ, TAR.XZ and TAR.ZST
- [ ] Extract those, plus RAR, ISO and CAB
- [ ] Open an archive like a folder: look inside, preview files, take out only what you need, add files to a ZIP
- [x] ZIP files with a password

## Converting

Right-click a file and choose "Convert to". Only types that will really work on this PC are offered.

| From | To |
|---|---|
| Pictures (JPG, PNG, HEIC, WebP, AVIF, TIFF, BMP, GIF, camera RAW, SVG) | JPG, PNG, PDF, ICO, GIF, BMP, TIFF, WebP* |
| PDF | Word, JPG, PNG, text |
| Word, OpenDocument, RTF | PDF, Word, text, web page, Markdown, OpenDocument, RTF |
| Markdown, web pages, text, code | PDF, Word, web page, Markdown |
| Excel, OpenDocument sheets | CSV, PDF, Excel, JSON, OpenDocument, Markdown table |
| CSV, TSV, JSON | Excel, CSV, JSON, YAML, Markdown table, web page |
| PowerPoint | PDF, PowerPoint, pictures |
| Video | MP4, GIF, MP3, WMV, WAV, FLAC, WebM*, MKV* |
| Sound | MP3, WAV, M4A, FLAC, WMA, OGG*, Opus* |
| Archives | ZIP, 7z, TAR and its compressed forms |
| Subtitles, fonts, contacts, calendars, Jupyter notebooks | SRT and VTT, TTF/OTF and WOFF, CSV, Python and others |

\* Needs FFmpeg, a free program that isn't installed on this PC yet. HEIC, AVIF and RAW need Microsoft's free extensions.

- [ ] All conversions in the table, for one file or many at once
- [ ] Options for quality, size and removing location data from photos
- [ ] Combine pictures and PDFs into one PDF, or split a PDF into pages ★
- [ ] Make an animated GIF from pictures ★
- [ ] Rotate pictures, without quality loss for JPG ★

## Search

- [ ] One box (Ctrl+K) for files, folders, commands, settings, and cloud and mail attachments
- [ ] Filters such as `kind:image`, `ext:pdf`, `size:>10mb`, `date:week`, `in:work`, `-draft`
- [ ] Search inside files with `text:invoice`, including PDF and Office documents
- [ ] Smart folders: save a search in the sidebar and it stays up to date

## Organising

- [x] Colour tags on files and folders
- [x] Coloured folder icons ★
- [x] Pin folders to the sidebar
- [ ] Click a tag to see everything that has it
- [ ] Notes and to-do lists attached to a folder
- [ ] Tidy up a folder by type or date, with a preview first
- [ ] Automatic rules for folders like Downloads, off until you turn them on, with undo
- [x] Find duplicate files by comparing their contents
- [ ] A map of what's taking up space

## Cloud, mail and code

- [ ] Google Drive and OneDrive in the sidebar: browse, search, open, upload, download
- [ ] Gmail and Outlook: attachments listed as files and searchable. Only a list, nothing is saved unless you download it
- [ ] Other mail providers ★
- [ ] GitHub: all your repositories and their code, live and not saved to disk
- [x] Open any public GitHub repository by pasting its link ★
- [ ] Dropbox, Box, S3 and many others through rclone, a free program ★

## Look and layout

- [x] 11 themes: Studio (your site's colours), Studio Light, Graphite, Daylight, Midnight, Evergreen, Ember, Orchid, Paper, Lavender, Contrast
- [ ] Theme picker and editor: make your own colours, or follow Windows' light and dark mode
- [ ] Choose text size, font, spacing, corner roundness and animations
- [ ] Rearrange the toolbar, sidebar, columns and preview, or hide what you don't use
- [ ] Settings page and a short welcome the first time you open it

## Windows

- [x] Snap layouts, high-resolution screens and full screen
- [ ] Win+E and folder links open Sift. You choose this, and one click puts Explorer back
- [ ] "Open in Sift" in Windows' right-click menu
- [ ] Optional: start with Windows, stay in the tray, open with your own hotkey
- [ ] Simple install and uninstall, no administrator rights needed

## Safety and privacy

- [ ] Sign-in happens in your browser with OAuth, so Sift never sees your Google or Microsoft password
- [ ] Sign-ins are stored encrypted for your Windows account, read-only unless you allow changes, and revoked where the service allows it when you disconnect
- [ ] Other mail providers use an app password, since many of them don't offer OAuth
- [x] Deleting goes to the Recycle Bin unless you ask for a permanent delete
- [x] No tracking and no ads

## Changed or left out

- **Force-unlocking files:** forcing a file away from a running program can damage it. Sift shows which program it is and offers to close it.
- **Merging text files line by line:** left out, because code editors do this better. Comparing files stays in.
- **BLAKE3 checksums:** left out, because download pages rarely list them.

## What I'll need from you

To sign in to Google, Microsoft or GitHub, Sift has to be registered once with each of them, and only you can do that. It's free, and Settings will guide you through it. For GitHub, you can use the Git sign-in already on this PC instead.
