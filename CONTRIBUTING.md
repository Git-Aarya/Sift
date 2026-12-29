# Helping with Sift

Thank you for having a look. Bugs, ideas and changes are all welcome.

## Something doesn't work

[Open an issue](https://github.com/Git-Aarya/Sift/issues/new/choose) and say what you did, what you expected and what happened instead. The version of Windows helps, and so does a picture. Look for private names in the picture before you send it.

## Something is missing

[FEATURES.md](FEATURES.md) lists what is there and what was left out on purpose. If it isn't in there, tell us what you want to get done, not only which button you want.

## Changing Sift

You need Windows 10 or 11, [Rust](https://rustup.rs) and the C++ build tools of Visual Studio. Set `SIFT_HOME` to the full path of an empty folder first. Then your copy has settings of its own and leaves the ones you use every day alone.

```
cargo run                  # build and start it
cargo test --workspace     # all tests, about a minute
```

The table in the [README](README.md#how-it-is-built) says what is in which folder. For anything larger than a repair, open an issue before you start, so that nobody works for nothing.

What a change should keep to:

- **Light.** No frameworks, no browser engine, nothing that runs in the background. Ask before you add a library.
- **Quick.** The drive and the network are never read on the thread that draws the window. That work goes through `work.run` or `work.slow`.
- **Safe.** Whatever reads files from strangers runs in the second process. Files are never lost: write the new one first, then replace the old one.
- **By keyboard.** Everything new can be reached and used without a mouse.
- **In plain words.** Short texts, no technical terms, and say what to do next when something fails.
- **With a test,** if it can be tested. Tests only touch files in the temporary folder.

Send one change per pull request, and say what it is for.

What you send in is published under the same [licence](LICENSE.md) as the rest of Sift.
