# A short tour of the Nushell notebook format. Run it with:
#   nu-studio run crates/nu-studio/examples/tour.nu
# Markers and markdown are comments, so `nu tour.nu` runs it too.

# %% md Tables
# Each cell's result is bound to $outN for later cells.
# %%
0..999 | each {|i| {i: $i, square: ($i * $i), even: ($i mod 2 == 0)}}
# %% Use the previous result
$out1 | where even | get square | math sum
# %% md Media
# Binary values are tagged with a MIME type from metadata, magic bytes or the file name.
# %%
0x[89504E470D0A1A0A0000000D49484452]
# %% Markdown text from metadata
"# Hello from a cell" | metadata set --content-type text/markdown
# %% nix Not yet: Nix cells come in milestone 4
(import <nixpkgs> {}).hello.version
