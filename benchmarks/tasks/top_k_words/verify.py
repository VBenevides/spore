from words import top_words

assert top_words("b a b c a b", 2) == ["b", "a"]
assert top_words("b a b c a b", 0) == []
assert top_words("b a b c a b", -1) == []
assert top_words("b a b c a b", 10) == ["b", "a", "c"]
assert top_words("", 3) == []
assert top_words("One one TWO two three", 2) == ["one", "two"]
assert top_words("x y z", 3) == ["x", "y", "z"]
print("ok")
