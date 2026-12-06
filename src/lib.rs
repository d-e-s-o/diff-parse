// Copyright (C) 2022-2026 Daniel Mueller <deso@posteo.net>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A crate for parsing unified diffs.

mod diff;
mod lines;

pub use diff::File;
pub use diff::Op;
pub use diff::Parser;
