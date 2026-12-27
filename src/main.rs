// Else a console window opens beside the GUI. Debug builds keep it, for their output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    baxter::gui::run()
}
