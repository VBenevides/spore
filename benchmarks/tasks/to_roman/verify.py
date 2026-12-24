from roman import to_roman

assert to_roman(1) == "I"
assert to_roman(4) == "IV"
assert to_roman(9) == "IX"
assert to_roman(14) == "XIV"
assert to_roman(1994) == "MCMXCIV"
assert to_roman(3999) == "MMMCMXCIX"
for bad in (0, -3, 4000):
    try:
        to_roman(bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"{bad} must raise ValueError")
print("ok")
