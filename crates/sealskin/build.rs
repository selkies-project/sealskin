// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Builds the C half of `pillow::jpeg` against the headers of the libjpeg-turbo turbojpeg-sys
//! builds and links.

fn main() {
    println!("cargo::rerun-if-changed=src/pillow/jpeg.c");
    let mut build = cc::Build::new();
    build.file("src/pillow/jpeg.c");
    if let Ok(include) = std::env::var("DEP_TURBOJPEG_INCLUDE") {
        for path in include.split(',') {
            build.include(path);
        }
    }
    build.compile("sealskin_jpeg");
}
