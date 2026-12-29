<div align="center">

<img src="docs/pictures/icon.png" width="96" alt="">

# Sift

**The ultra-lightweight, native replacement for Windows File Explorer.**<br>
~6 MB of memory when idle, no telemetry, no Electron. It opens at once, stays out of the way, and does more than the one that comes with Windows.

[![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0047ff?style=flat-square)](#get-it)
[![Written in Rust](https://img.shields.io/badge/written%20in-Rust-0047ff?style=flat-square)](#how-it-is-built)
[![No tracking](https://img.shields.io/badge/tracking-none-0047ff?style=flat-square)](#privacy)
[![Licence: PolyForm Noncommercial](https://img.shields.io/badge/licence-PolyForm%20Noncommercial-0047ff?style=flat-square)](LICENSE.md)

[See it move](#see-it-move) · [Accounts](#your-accounts-right-next-to-your-files) · [What it does](#what-it-does) · [Keyboard](#made-for-the-keyboard) · [Looks](#make-it-yours) · [Get it](#get-it) · [Privacy](#privacy) · [Every feature](FEATURES.md)

<img src="docs/pictures/window.png" alt="Sift with a folder open and the preview of a silver logo beside it">

<table>
<tr>
<td align="center"><b>10 MB</b><br><sub>the whole program</sub></td>
<td align="center"><b>5 to 7 MB</b><br><sub>of memory with a folder open</sub></td>
<td align="center"><b>0.15 seconds</b><br><sub>until the window is there</sub></td>
<td align="center"><b>1.5 million files</b><br><sub>searched by name in under 0.05 seconds</sub></td>
</tr>
</table>

<sub>Measured on one laptop with Windows 11.</sub>

</div>

## See it move

<div align="center">
<img src="docs/pictures/demo.png" alt="A short tour: previews, Quick Look, the search box, themes, two folders side by side, an open archive, new names for many files, the map of used space, and the letters for the keyboard">
</div>

## Your accounts, right next to your files

Your files aren't only on your PC. Sift puts your cloud drives, your mail and your code in the same window, so you don't have to look for them in browser tabs.

<img src="docs/pictures/accounts.png" alt="Google Drive on the left and the attachments from Gmail on the right, in one window. The sidebar also has OneDrive, two Outlook accounts and GitHub">

<sub>Google Drive next to the attachments from Gmail. The files are examples.</sub>

| | |
|---|---|
| **Google Drive, OneDrive** | Folders like any other: browse, search, open, upload and download |
| **Gmail, Outlook** | Every attachment in one list, with who sent it and what the mail was about. Nothing is saved unless you download it |
| **GitHub** | All your repositories and the code in them, without cloning. Any public one opens by its link |
| **Other mail** | Any provider with IMAP |
| **Dropbox, Box, S3 and many more** | Through [rclone](https://rclone.org), a free program |

- **As many as you like.** Work and private, side by side, each with a name of your own
- **One search.** <kbd>Ctrl</kbd> <kbd>K</kbd> finds what is in your accounts together with what is on your PC
- **Safe.** You sign in in your browser, Sift never sees your Google or Microsoft password, and it can only read until you allow changes

Google, Microsoft and GitHub need a free setup once: [how to connect](#accounts). These connections pass their tests, but Google and Microsoft haven't been tried with real accounts yet. If something doesn't work, [open an issue](https://github.com/Git-Aarya/Sift/issues/new/choose).

## What it does

<table>
<tr>
<td width="50%" valign="top">
<img src="docs/pictures/find.png" alt="The search box with a setting, two commands and a file">
<h3>One box for everything</h3>
<kbd>Ctrl</kbd> <kbd>K</kbd> finds files, folders, programs, commands and settings, and what is in your accounts. It looks inside documents too, and takes filters such as <code>kind:image</code> or <code>date:week</code>.
</td>
<td width="50%" valign="top">
<img src="docs/pictures/look.png" alt="A large preview of a picture above the window">
<h3>Look without opening</h3>
<kbd>Space</kbd> shows pictures, PDFs, Word and Excel files, code, tables, archives and fonts in large, and plays sound. The arrow keys go on to the next file.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/pictures/split.png" alt="Two folders side by side in an orange theme">
<h3>Two folders at once</h3>
<kbd>F6</kbd> splits the window, <kbd>F7</kbd> copies to the other side and <kbd>F8</kbd> moves. There are tabs and columns as well, and workspaces that bring a set of tabs back.
</td>
<td valign="top">
<img src="docs/pictures/archive.png" alt="A ZIP file, open like a folder">
<h3>Archives are folders</h3>
Open a ZIP, 7z, RAR or TAR like any folder, look at the files in it and take out what you need. Packing and unpacking are in the right-click menu.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/pictures/convert.png" alt="The choice of types to turn a picture into">
<h3>Turn a file into another type</h3>
Pictures, PDFs, Word and Excel files, slides, sound and video. Sift offers what works on your PC, for one file or a hundred.
</td>
<td valign="top">
<img src="docs/pictures/rename.png" alt="New names for six pictures, next to the old ones">
<h3>New names for many files</h3>
Numbers, dates, find and replace. You see every new name before anything changes, and one undo brings all the old ones back.
</td>
</tr>
<tr>
<td valign="top">
<img src="docs/pictures/space.png" alt="A map of the largest files in a folder">
<h3>See what takes up space</h3>
A map of any folder or drive, with the largest files next to it, and a search for duplicates that compares what is really in them.
</td>
<td valign="top">
<img src="docs/pictures/photos.png" alt="Six pictures as a grid in a light theme">
<h3>Every folder its own view</h3>
Details, tiles, a grid or columns, and Sift remembers which. Folders full of pictures turn into a grid by themselves.
</td>
</tr>
</table>

**And there is more:**

- **Phones.** Phones and cameras on a cable open like folders. Quick Share sends files over Wi-Fi with a QR code
- **Order.** Colour tags, notes and to-dos on folders, smart folders that fill themselves, and rules that tidy up your downloads
- **Tools.** Compare files and folders, checksums, your own scripts, a terminal in every folder, and "What's using this?" for files that can't be deleted
- **Undo** for nearly everything

The [list of every feature](FEATURES.md) also says what hasn't been tried for real yet.

## Made for the keyboard

Tap <kbd>Alt</kbd>, and everything you can click gets a letter. Type it, and it is clicked.

<img src="docs/pictures/letters.png" alt="The window with a small letter on every button, folder and file">

| Keys | What they do |
|---|---|
| <kbd>Ctrl</kbd> <kbd>K</kbd> | Find anything |
| <kbd>Space</kbd> | Look into a file |
| <kbd>Ctrl</kbd> <kbd>L</kbd> | Type an address |
| <kbd>Ctrl</kbd> <kbd>M</kbd> | Move to a folder you pick |
| <kbd>F6</kbd>, <kbd>F7</kbd>, <kbd>F8</kbd> | Split the window, copy across, move across |
| <kbd>F2</kbd>, <kbd>Shift</kbd> <kbd>F2</kbd> | Rename one, rename many |
| <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>E</kbd> | Convert to another type |
| <kbd>Ctrl</kbd> <kbd>Z</kbd>, <kbd>Ctrl</kbd> <kbd>Y</kbd> | Undo, redo |
| <kbd>F1</kbd> | All shortcuts. Every one of them can be changed |

## Make it yours

<img src="docs/pictures/themes.png" alt="One window, cut into slices that show all 11 themes">

One window in all 11 themes, and there is an editor for your own colours. Put the toolbar, the sidebar, the columns and the start page in the order you like, hide what you don't need, and choose the font, the spacing and how round the corners are.

## Get it

**[Download Sift.exe](https://github.com/Git-Aarya/Sift/releases/latest/download/Sift.exe)** and start it. That is the whole program: one file of 10 MB for Windows 10 and 11 (64-bit), with nothing to install first. There is a [ZIP](https://github.com/Git-Aarya/Sift/releases/latest/download/Sift.zip) as well, and every version is on the [releases page](https://github.com/Git-Aarya/Sift/releases).

> [!NOTE]
> The first time, Windows may say that it protected your PC. It does that for programs that few people have downloaded and that aren't signed with a paid certificate. **More info > Run anyway** starts it. The page of each release has the checksum of the file, so that you can check it.

Sift runs from anywhere, without installing. **Settings > Windows** installs it for your account and lets you choose what it takes over from Explorer: Win+E, folders that other programs open, an entry in the right-click menu. Every switch works both ways, uninstalling is on the same page, and none of it needs administrator rights.

To build it yourself instead, you need [Rust](https://rustup.rs) and the C++ build tools of Visual Studio, and a few minutes:

```
git clone https://github.com/Git-Aarya/Sift.git
cd Sift
cargo build --release
target\release\sift.exe
```

To try it without touching the settings you have, start it with `SIFT_HOME` set to the full path of any empty folder.

### Accounts

Google, Microsoft and GitHub only let programs sign people in that are registered with them. Nobody has done that for Sift, so you do it once for yourself. It is free, and **Settings > Accounts** leads through every step. GitHub also takes the sign-in that Git has on your PC.

## Privacy

- Signing in happens in your browser. Sift never sees those passwords, and Windows encrypts what it gets for your user account.
- Accounts can only be read until you allow changes.
- Attachments are listed and not saved, unless you download one.
- No tracking, no ads and no server of its own. Sift only talks to the services you connect.

## How it is built

Rust and plain Windows calls. Sift draws everything itself, on the processor, so there is no browser engine, no graphics driver and no toolkit in the program. Whatever is slow or could crash, such as copying, converting and previews, runs in a second process that ends when it is done.

<details>
<summary><b>What is in which folder</b></summary>

| Folder | What is in it |
|---|---|
| `src` | The window, the pages and everything you see |
| `crates/gfx` | Drawing shapes, pictures and text |
| `crates/fileops` | Copying, moving, deleting, renaming, the Recycle Bin |
| `crates/index` | The list of all files and the search in it |
| `crates/archive` | ZIP, 7z, TAR and the others |
| `crates/convert` | Turning files into other types, and reading them for previews |
| `crates/connect` | Google Drive, OneDrive, Gmail, Outlook, IMAP, GitHub, rclone, phones on a cable |
| `crates/integrate` | Win+E, folder links, installing, the taskbar menu |
| `crates/git`, `crates/diff`, `crates/syntax`, `crates/note` | Git status, comparing, colours for code, notes |
| `crates/rename`, `crates/tidy`, `crates/share` | New names for many files, tidying up, sharing over Wi-Fi |
| `crates/access` | What screen readers get to know |
| `crates/longpath` | Paths past 260 characters, whatever Windows is set to, and getting rid of temporary files |

</details>

`cargo test --workspace` runs all tests. They only touch files in the temporary folder.

## Help to make it better

Found something that doesn't work, or missing something? [Open an issue](https://github.com/Git-Aarya/Sift/issues/new/choose). [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and change Sift.

## Licence

Sift is source available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md). In plain words: use it, read it, change it and share it for anything that isn't commercial, and help to make it better. Selling it, or using it to make money, is not allowed. The licence itself is what counts.

Sift is built with free software by other people, which has its own licences: [THIRD-PARTY.txt](THIRD-PARTY.txt).
