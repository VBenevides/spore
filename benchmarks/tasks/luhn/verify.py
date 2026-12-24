from luhn import valid

assert valid("79927398713") is True
assert valid("79927398714") is False
assert valid("0") is False
assert valid("00") is True
assert valid("1234") is False
assert valid("12a4") is False
assert valid("") is False
assert valid("4111111111111111") is True
print("ok")
