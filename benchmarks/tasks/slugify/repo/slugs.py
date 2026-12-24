def slugify(text):
    return "".join(
        char if char.isalnum() else "-" for char in text.lower()
    ).strip("-")
