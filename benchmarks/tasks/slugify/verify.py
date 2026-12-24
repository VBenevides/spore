from slugs import slugify

assert slugify("Hello, World!") == "hello-world"
assert slugify("  A  B  ") == "a-b"
assert slugify("---") == ""
assert slugify("a1---b2") == "a1-b2"
assert slugify("") == ""
assert slugify("One") == "one"
assert slugify("a--b") == "a-b"
print("ok")
