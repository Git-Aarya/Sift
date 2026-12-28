//! Scripts people can start from: useful as they are, and short enough to learn from.

use crate::config::Script;

/// Name, file types, whether it asks first, and the script itself in PowerShell.
pub const EXAMPLES: [(&str, &str, bool, &str); 5] = [
    ("List of files as text", "", false, r#"# One line for each file, ready to be copied.
$files | ForEach-Object {
    Get-Item -LiteralPath $_ | Select-Object -ExpandProperty FullName
}"#),
    ("Resize pictures to 1920 pixels", "jpg, jpeg, png, bmp", false, r#"# Makes a smaller copy beside each picture. A copy that is there already is never replaced.
Add-Type -AssemblyName System.Drawing
foreach ($path in $files) {
    $item = Get-Item -LiteralPath $path
    $out = Join-Path $item.DirectoryName ($item.BaseName + '-1920.jpg')
    $image = [Drawing.Image]::FromFile($path)
    try {
        $scale = [Math]::Min([double]1, 1920 / [Math]::Max($image.Width, $image.Height))
        $width = [Math]::Max(1, [int]($image.Width * $scale))
        $height = [Math]::Max(1, [int]($image.Height * $scale))
        $copy = [Drawing.Bitmap]::new($image, $width, $height)
        try {
            $stream = [IO.File]::Open($out, [IO.FileMode]::CreateNew)
            try { $copy.Save($stream, [Drawing.Imaging.ImageFormat]::Jpeg) }
            finally { $stream.Dispose() }
            $out
        } finally { $copy.Dispose() }
    } finally { $image.Dispose() }
}"#),
    ("Unblock downloaded files", "", true, r#"# Windows then no longer warns when they are opened. Only for files you trust.
foreach ($path in $files) {
    Unblock-File -LiteralPath $path
    $path
}"#),
    ("Remove empty folders", "", true, r#"# Looks through the chosen folders. The deepest go first, so what they leave empty goes too.
function Clean($folder) {
    foreach ($sub in Get-ChildItem -LiteralPath $folder -Directory -Force) {
        if ($sub.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
        Clean $sub.FullName
        if (!(Get-ChildItem -LiteralPath $sub.FullName -Force | Select-Object -First 1)) {
            Remove-Item -LiteralPath $sub.FullName -Force
            $sub.FullName
        }
    }
}
foreach ($path in $files) {
    if (Test-Path -LiteralPath $path -PathType Container) { Clean $path }
}"#),
    ("Number files as 001, 002\u{2026}", "", true, r#"# In the order they are listed. Stops when a name is taken.
$i = 1
foreach ($path in $files) {
    $item = Get-Item -LiteralPath $path
    if (!$item.PSIsContainer) {
        $name = '{0:000}{1}' -f $i, $item.Extension
        Rename-Item -LiteralPath $path -NewName $name
        "$($item.Name) is now $name"
        $i++
    }
}"#),
];

pub fn example(i: usize) -> Script {
    let (name, types, ask, text) = EXAMPLES[i];
    Script { name: name.into(), types: types.into(), text: text.into(), show: true, ask, ..Script::default() }
}
