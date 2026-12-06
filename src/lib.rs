// Copyright (C) 2022 Daniel Mueller <deso@posteo.net>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A crate for parsing unified diffs.

mod diff;

pub use diff::File;
pub use diff::Op;
pub use diff::Parser;
