# Sift

A file explorer for Windows that opens at once, stays out of the way and does more than the one that comes with Windows.

![Sift with a folder and the preview of a picture](docs/pictures/folder.png)

- **Light.** One program of about 10 MB. A window with a folder open takes 5 to 7 MB of memory and no processor time while it waits.
- **Quick.** It opens in about 0.15 seconds and finds a name among 1.5 million files in a few hundredths of a second.
- **Made for the keyboard.** Tap Alt and everything you can click gets a letter. Every shortcut can be changed.
- **Yours.** 11 themes and an editor for more; put the toolbar, the sidebar, the columns and the start page in the order you like.

## What it does

- Tabs, two folders side by side, or folders in columns. Quick Look with Space, and a preview for almost anything
- One box for everything (Ctrl+K): files, folders, programs, commands, settings, and what is in your accounts. It also looks inside files
- Google Drive, OneDrive, GitHub, and the attachments in Gmail and Outlook, right in the sidebar, with as many accounts of each as you like
- Archives open like folders, and so do phones and cameras on a cable. The right-click menu makes and unpacks archives
- Converts pictures, documents, tables, sound and video into each other
- Renames many files at once, finds duplicates, compares files and folders, tidies up, shows what takes up space, and sends files to a phone
- Undo for nearly everything

[FEATURES.md](FEATURES.md) has the whole list, with the shortcuts and what hasn't been tried for real yet.

| | |
|---|---|
| ![Photos in a light theme](docs/pictures/photos.png) | ![Two folders side by side](docs/pictures/split.png) |
| ![What takes up space](docs/pictures/space.png) | ![New names for many files](docs/pictures/rename.png) |

## Getting it

Sift needs Windows 10 or 11, and has to be built from the source for now. With [Rust](https://rustup.rs) and the C++ build tools of Visual Studio installed:

```
git clone https://github.com/Git-Aarya/Sift.git
cd Sift
cargo build --release
target\release\sift.exe
```

It runs from anywhere, without installing. **Settings > Windows** installs it for your account and lets you choose what it takes over from Explorer: Win+E, folders that other programs open, an entry in the right-click menu. Every switch works both ways, and uninstalling is on the same page. None of it needs administrator rights.

To try it without touching the settings you have, start it with `SIFT_HOME` set to any empty folder.

### Accounts

Google, Microsoft and GitHub only let programs sign people in that are registered with them. Nobody has done that for Sift, so you do it once for yourself. It is free, and **Settings > Accounts** leads through every step. GitHub also takes the sign-in that Git has on your PC.

## Privacy

- Signing in happens in your browser. Sift never sees those passwords, and Windows encrypts what it gets for your user account.
- Accounts can only be read until you allow changes.
- Attachments are listed and not saved, unless you download one.
- No tracking, no ads and no server of its own. Sift only talks to the services you connect.

## How it is built

Rust and plain Windows calls. Sift draws everything itself, on the processor, so there is no browser engine, no graphics driver and no toolkit in the program. Whatever is slow or could crash, such as copying, converting and previews, runs in a second process that ends when it is done.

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

`cargo test --workspace` runs all tests. They only touch files in the temporary folder.

## Licence

Sift is source available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md). In plain words: use it, read it, change it and share it for anything that isn't commercial, and help to make it better. Selling it, or using it to make money, is not allowed. The licence itself is what counts.

Sift is built with free software by other people, which has its own licences: [THIRD-PARTY.txt](THIRD-PARTY.txt).
