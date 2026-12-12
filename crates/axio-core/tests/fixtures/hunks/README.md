# Hunk fixtures

Cases for keeping or putting back parts of a file change. `axio-core`'s
`changes::merge` runs them (`merge_keeps_chosen_hunks`), and the desktop's
diff model runs the same files, so both agree on what a choice writes.

Each case is a folder of plain files:

- `before`: the file before the change (empty: the change created it).
- `after`: the file after the change.
- `keep`: one `1` (keep as in `after`) or `0` (put back as in `before`)
  per hunk, in file order. Whitespace is ignored.
- `expected`: the file the choice writes.

Hunks are a line diff's changes grouped as a unified diff groups them with
three lines of context: changes at most six unchanged lines apart are one
hunk. A line's ending is part of the line, so a CRLF to LF change is a
change. A file with a NUL byte is binary: one hunk for the whole file.
Lines are unique within a case, so any line diff aligns them the same way.
Files are byte-exact (`.gitattributes`).
