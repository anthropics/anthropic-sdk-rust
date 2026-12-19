fix(client): report a profile of a later format version as Unsupported, whatever its shape

`ConfigDir::load` checked the shape of a profile file before its format version. A file of a later major version failed with `io::ErrorKind::InvalidData` unless it still had the shape of version 1. It now fails with `Unsupported`, as documented. A `version` that is a number is read like one that is a string, as in a credentials file, so a profile with `"version": 1` now loads.
