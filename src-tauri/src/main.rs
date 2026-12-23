#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    ntfs_bridge_lib::run()
}
