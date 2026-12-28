//! Names for everything on screen that can be clicked, hovered or focused.

use crate::cmd::Cmd;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Wid {
    #[default]
    None,
    /// Swallows clicks without doing anything: the body of a panel.
    Solid,
    /// Closes whatever floats above the window.
    Scrim,
    /// A part of the title bar that moves the window.
    Drag,
    Minimize,
    Maximize,
    CloseWindow,
    /// A button that runs a command.
    Do(Cmd),

    Tab(u16),
    TabClose(u16),
    NewTab,

    Side(u16),
    SideFold(u16),
    SideAction(u16),
    SideBlank,
    SideEdge,

    /// Pane, then part of the path.
    Crumb(u8, u8),
    CrumbNext(u8, u8),
    PathBlank(u8),
    PathField,
    PathHint(u8),
    SearchBox,

    /// Pane, then position in the list.
    Row(u8, u32),
    RowCheck(u8, u32),
    RenameField,
    Group(u8, u16),
    Head(u8, u8),
    HeadEdge(u8, u8),
    /// Empty space in a file list.
    Blank(u8),
    FilterField(u8),
    FilterClear(u8),
    PaneEdge,
    /// A button on a page that stands in for a file list.
    PageButton(u8, u8),
    Choice(u8),

    Bar(Bar),
    PreviewEdge,
    Preview(u8),

    /// Level, then item.
    Menu(u8, u16),
    /// Item, then colour, in a row of colours inside a menu.
    Swatch(u16, u8),
    PaletteField,
    PaletteRow(u16),
    PaletteChip(u8),

    Dialog(u16),
    DialogField(u8),
    /// Something on the settings page or the home page, numbered as it was drawn.
    Set(u16),
    SetField(u8),
    Home(u16),
    Card(u16),

    Toast(u16),
    ToastAction(u16),
    ToastClose(u16),
    Job(u16),
    JobStop(u16),
    JobPause(u16),
    Shelf(u16),
    Look(u8),
    Zoom,
}

/// Which scrolling area a scroll bar belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Bar {
    Side,
    Pane(u8),
    Preview,
    Palette,
    Page,
    Menu(u8),
    Dialog,
}
