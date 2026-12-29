// Copyright (c) 2026 Džiugas Eiva
//
// SPDX-License-Identifier: AGPL-3.0-only
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published by
// the Free Software Foundation, version 3.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! Build-script support shared by the Panicbox binaries.
//!
//! Each binary embeds a Windows `VERSIONINFO` resource generated from the package's Cargo metadata, so Explorer, crash
//! reports and code signing see its product name and version.

use std::{env, fs, path::PathBuf};

/// Windows file type recorded in the version resource.
pub enum FileType {
    /// A DLL, linked into the crate's `cdylib`.
    Dll,
    /// An executable, linked into the crate's binaries.
    App,
}

/// Embeds a version resource for the package being built. Call this from `build.rs`.
pub fn embed_version_info(file_type: FileType, file_description: &str, original_filename: &str) {
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("Cargo did not set {name}"));
    let part = |name: &str| var(name).parse::<u16>().unwrap_or_else(|_| panic!("{name} does not fit a version resource"));
    let numeric = format!("{},{},{},0", part("CARGO_PKG_VERSION_MAJOR"), part("CARGO_PKG_VERSION_MINOR"), part("CARGO_PKG_VERSION_PATCH"));
    let version = var("CARGO_PKG_VERSION");
    let prerelease = if var("CARGO_PKG_VERSION_PRE").is_empty() { 0 } else { 0x2 };
    let vft = match file_type {
        FileType::Dll => 0x2,
        FileType::App => 0x1,
    };
    let stem = original_filename.rsplit_once('.').map_or(original_filename, |(stem, _)| stem);
    let strings = [
        ("FileDescription", file_description),
        ("FileVersion", &version),
        ("InternalName", stem),
        ("LegalCopyright", "Copyright (c) 2026 Džiugas Eiva. Licensed under AGPL-3.0-only."),
        ("OriginalFilename", original_filename),
        ("ProductName", "Rusty's Panic Box"),
        ("ProductVersion", &version),
    ]
    .iter()
    .map(|(key, value)| format!("      VALUE \"{key}\", \"{}\"\n", value.replace('"', "\"\"")))
    .collect::<String>();

    // The script is written as UTF-8. 0x40004 is VOS_NT_WINDOWS32, 0x1 and 0x2 are VFT_APP and VFT_DLL; 0x809 and 1200
    // are English (United Kingdom) and UTF-16.
    let rc = format!(
        "#pragma code_page(65001)\n\
         1 VERSIONINFO\n\
         FILEVERSION {numeric}\n\
         PRODUCTVERSION {numeric}\n\
         FILEFLAGSMASK 0x3F\n\
         FILEFLAGS {prerelease:#x}\n\
         FILEOS 0x40004\n\
         FILETYPE {vft:#x}\n\
         FILESUBTYPE 0x0\n\
         BEGIN\n  BLOCK \"StringFileInfo\"\n  BEGIN\n    BLOCK \"080904B0\"\n    BEGIN\n{strings}    END\n  END\n  \
         BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x809, 1200\n  END\nEND\n"
    );
    let rc_path = PathBuf::from(var("OUT_DIR")).join("version.rc");
    fs::write(&rc_path, rc).expect("failed to write the version resource script");

    let result = match file_type {
        FileType::Dll => embed_resource::compile_for_cdylib(&rc_path, embed_resource::NONE),
        FileType::App => embed_resource::compile(&rc_path, embed_resource::NONE),
    };
    result.manifest_optional().expect("failed to compile the version resource");
}
