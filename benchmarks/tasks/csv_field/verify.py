from csvout import field

assert field("a") == "a"
assert field("") == ""
assert field("a,b") == '"a,b"'
assert field('a"b') == '"a""b"'
assert field(" a") == '" a"'
assert field("a ") == '"a "'
assert field("a\nb") == '"a\nb"'
assert field("plain text") == "plain text"
print("ok")
