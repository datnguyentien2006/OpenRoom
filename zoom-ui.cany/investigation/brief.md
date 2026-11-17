# Brief

**Question:** What is the Zoom Android meeting client's user-interface structure - its screen inventory, navigation graph, control grouping and state variations - expressed abstractly enough to inform a clean-room web UI?

**Purpose:** Learning and clean-room rebuild. Derive an abstract UI specification in the author's own words to inform a web meeting UI for the Zoom Rust project. No APK asset, string, colour, dimension or decompiled code is to be copied into the product tree or docs.

**Targets:**
- C:\Zoom-Rust\Zoom-APK\base.apk
- C:\Zoom-Rust\Zoom-APK\split_config.xhdpi.apk

**Constraints:**
- Deep mode: the app's code, files and resources may be read
- Clean room: nothing inside the target may be reproduced - no drawables, icons, fonts, layout XML, string text, colour values, exact dimensions, trade dress or decompiled code
- The output is ABSTRACT structure only: screen inventory, navigation edges, control grouping, state variations
- The rebuild's visuals, palette, icons and copy are designed independently

**Done when:** An abstract screen inventory and navigation graph, with control groupings and state variations per screen, recorded as findings with evidence, and written up as docs/ui/apk-ui-study.md.
