Fix `backoff` in `retry.py`.

It returns the wait in seconds before retry number `attempt`. The first
retry waits 1 second, and each later retry doubles the wait up to a cap of
30 seconds.

Rules:

- `backoff(1)` returns 1, `backoff(2)` returns 2, `backoff(5)` returns 16.
- `backoff(6)` returns 30, because 32 exceeds the cap.
- `backoff(20)` returns 30.
- An attempt below 1 raises `ValueError`.

Check your work with:

```bash
python3 -c "from retry import backoff; print([backoff(n) for n in range(1, 8)])"
```
