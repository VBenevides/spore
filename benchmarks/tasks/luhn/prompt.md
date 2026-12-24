Fix `valid` in `luhn.py`.

It checks a card number with the Luhn rule: starting from the right, double
every second digit, subtract 9 from a result above 9, and accept when the
total ends in 0.

Rules:

- `valid('79927398713')` returns `True`.
- `valid('79927398714')` returns `False`.
- A text with fewer than two digits, or with a character that is not a
  digit, returns `False`.

Check your work with:

```bash
python3 -c "from luhn import valid; print(valid('79927398713'))"
```
