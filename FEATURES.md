# What Sift does

Everything here is built. ★ marks ideas that weren't asked for. The [last part](#not-tried-for-real-yet) lists what hasn't been tried outside of tests yet.

## Speed and memory

- Opens in about 0.15 seconds
- Uses 5 to 7 MB of memory with a folder open, and no processor time while idle
- One program file of about 10 MB. No graphics driver, browser engine or background service
- Copying, converting and previews run in small processes of their own. They close when they're done, so their memory is given back and a crash can't take the window down
- Finds a name among 1.5 million files in 9 to 40 milliseconds

These numbers come from one laptop with Windows 11.

## Getting around

- Tabs: open, close, reopen, duplicate, drag into another order, and a list of them when there are many
- Two folders side by side in one tab, or each folder in a column beside the last one, as in the Finder
- An address bar you can click or type in, with suggestions. It also takes network addresses, paths into archives and GitHub links. A full path works in the search box too
- Back, forward and up, returning to where you had scrolled
- A sidebar with pinned folders, drives, accounts, tags, smart folders, Linux (WSL) folders and network computers. Drag or Alt+arrow to put your own entries in order, F2 to rename them
- Phones and cameras on a cable, next to the drives: photos as a grid with the newest first, to look at, copy, rename and delete ★
- Workspaces: a set of tabs under a name, opened again with one click
- A start page with pinned folders, open to-dos, recent files, drives and accounts, in the order you like
- Folders update by themselves. Tabs and the window come back next time
- The Recycle Bin inside the app, with restore

## Keyboard

Everything works without a mouse. These are the defaults, and all of them can be changed in the settings.

| Keys | What they do |
|---|---|
| Tap Alt | Shows a letter on everything you can click; type it to "click" |
| Tab, Ctrl+0 | Move between the filters, the files and the sidebar |
| Ctrl+Space, Insert | Pick single files without letting go of the others |
| Ctrl+K | Search files, folders, programs, settings and commands |
| Ctrl+L | Type an address |
| Ctrl+F, Ctrl+Shift+F | Search in this folder, search with filters |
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

Screen readers get names, roles and changes for everything on screen ★

## Viewing files

- Details, tiles, grid and columns, remembered for each folder. Folders full of pictures become a grid by themselves
- Sort and group by name, date, type or size. Choose and resize the columns, and drag them into another order
- Start typing to filter the folder, or to jump to a name
- Thumbnails for pictures, videos, documents and fonts
- Quick Look with Space: pictures, PDFs, Word and Excel files, code with colours, Markdown, tables, archives, fonts and more
- Listen to sound files right there: play, pause (P) and jump around in them (Ctrl+Left and Ctrl+Right)
- A preview pane at the right or below, with details such as size, camera and length. Photos say where they were taken, with a link to a map ★
- Log files keep scrolling in the preview while a program writes to them
- Folder sizes next to each folder
- Git status next to files, and the branch at the bottom ★

## Working with files

- Copy, move, rename, delete, drag and drop, new files and folders, all with undo and redo. The menu for new files has the types of your other programs as well
- Files and folders straight from other programs, by dragging or pasting: mails and attachments from Outlook, files on a remote desktop, or folders out of a ZIP file open in another window ★
- The other way round too: drag things out of a ZIP file, an account or a phone onto the desktop or into any program
- "Move to…" and "Copy to…": a box with search, your last folders on top, and new folders made right there. They work from inside ZIP files, phones and accounts too
- Copying shows speed and time left, and can be paused. When a file exists already, both are shown to compare: replace, skip or keep both
- Default apps: choose what opens all photos, videos, music, documents and so on, and another program for single formats
- Rename many at once: patterns (regex), numbers, dates and photo details, with a live preview
- Paste a screenshot, picture or text and it becomes a file
- The shelf: collect files from several folders, then move, copy or zip them together
- Your own scripts (PowerShell, Python or anything else) on the selected files, and a terminal in the current folder
- Windows' own right-click menu, with the entries of other programs
- Copy a path in several styles: quoted, with forward slashes, for Linux ★
- "What's using this?" names the program that locks a file and offers to close it
- Names that pretend to be another type of file, with letters that turn the writing around, are shown for what they are ★
- Checksums (MD5, SHA-1, SHA-256, SHA-512), with a box for the expected one
- Compare two text files or two folders side by side, and copy missing files across
- Quick Share: send files to a phone over Wi-Fi with a QR code and a private link that expires
- Eject drives, connect network drives, keep OneDrive files on this PC or free their space ★

## Archives

- Create ZIP, 7z, TAR, TAR.GZ, TAR.XZ and TAR.ZST, with a password for ZIP
- Extract those, and RAR, ISO, CAB and a few more
- Open an archive like a folder: look inside, search it, preview files, take out what you need. In a ZIP you can also add, rename and delete files and make folders
- Look into disk images such as ISO files, or mount them as a drive ★

## Converting

Right-click a file and choose "Convert to". Only types that really work on this PC are offered.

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

\* Needs FFmpeg, a free program. HEIC, AVIF and RAW need Microsoft's free extensions, and most Office types need Microsoft Office or LibreOffice.

- One file or many at once, with options for quality and size
- Smaller copies of pictures and videos, and copies without the place and camera in them ★
- Pictures and PDFs into one PDF, or a PDF into its pages ★
- An animated GIF from pictures, and rotating pictures, without quality loss for JPG ★

## Search

- One box (Ctrl+K) for files, folders, programs, commands, settings, notes, and what is in your accounts
- Filters such as `kind:image`, `ext:pdf`, `size:>10mb`, `date:week`, `modified:march`, `in:work`, `-draft`, also as buttons on the page with the results
- Search inside files with `text:invoice`, including PDF, Office and RTF documents
- Words work without their accents: `cafe` finds "Café"
- Smart folders: save a search in the sidebar and it stays up to date

## Organising

- Colour tags with names of your own on files and folders. Click a tag to see everything that has it
- Coloured folder icons, notes and to-do lists on folders ★
- Tidy up a folder by type, date or your own rules, with a preview first and undo
- Automatic rules for folders like Downloads, off until you turn them on
- Find duplicate files by comparing their contents. Before the last copy of something goes, Sift asks
- A map of what's taking up space

## Cloud, mail and code

- Google Drive and OneDrive in the sidebar: browse, search, open, upload, download
- Gmail and Outlook: attachments listed as files and searchable. Only a list; nothing is saved unless you download it
- As many accounts of each service as you like, with names of your own
- Other mail providers over IMAP ★
- GitHub: all your repositories and their code, live and not saved to disk. Any public repository opens by its link ★
- Dropbox, Box, S3 and many others through rclone, a free program ★

## Look and layout

- 11 themes, light and dark, or following Windows, and an editor for your own colours
- Text size, font, spacing, corner roundness and animations
- Toolbar, sidebar, columns, preview, status bar and start page: put them in order, or hide what you don't use
- A settings page with search, a short welcome, and a copy of all settings for another PC

## Windows

- Win+E, folder links and "Open in Sift" in the right-click menu. You choose each of them, and one click puts Explorer back
- Starts with Windows if you like, waits in the background so windows open at once, and opens with a hotkey of your own
- Pinned folders in the menu of the taskbar button ★
- Installs and uninstalls from its own settings, without administrator rights
- Snap layouts, high-resolution screens and full screen

## Safety and privacy

- Signing in happens in your browser with OAuth, so Sift never sees your Google or Microsoft password
- Sign-ins are stored encrypted for your Windows account and only allow reading until you allow changes. Google is told to end them when you disconnect; the others have a page for that, which Sift opens
- Other mail providers use an app password, since many of them don't offer OAuth
- Deleting goes to the Recycle Bin unless you ask for a permanent delete
- No tracking and no ads. Sift only talks to the services you connect

## Changed or left out

- **Force-unlocking files:** taking a file away from a running program can damage it. Sift names the program and offers to close it.
- **Merging text files line by line:** code editors do this better. Comparing files stays in.
- **BLAKE3 checksums:** download pages rarely list them.

## Not tried for real yet

These parts are built and pass their tests, but nobody has used them outside of tests:

- Signing in to Google, Microsoft, other mail providers and rclone. GitHub was only tried without signing in
- Quick Share with a phone
- Phones and cameras on a cable
- Folders on another computer, and signing in to one
- Asking for administrator rights when a file needs them
- The types that need FFmpeg
- Listening to it with a screen reader

Google, Microsoft and GitHub each want an app to be registered once before anybody can sign in, which only the owner of an account can do. It's free, and Settings > Accounts leads through every step. For GitHub, the sign-in that Git already has on the PC works as well.
