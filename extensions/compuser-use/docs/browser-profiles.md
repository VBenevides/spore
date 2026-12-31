# Managed browser profiles

`ProfileStore` keeps named profiles below one private host directory on Linux.
No browser factory uses it yet. It does not read or write browser data.

- `Create` makes an empty profile. `Open` never creates one.
- One lease owns a profile at a time.
- Identifiers cannot contain paths. Symlinked and non-private profiles are refused.
- `Delete` removes one idle profile. A fresh browser start never calls it.

Clear-cache, clear-site-data, size limits, and engine compatibility need the browser adapter.
