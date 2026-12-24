def encode(text):
    if not text:
        return ""
    parts = []
    current = text[0]
    count = 1
    for char in text[1:]:
        if char == current:
            count += 1
            continue
        if count > 1:
            parts.append(f"{current}{count}")
        else:
            parts.append(current)
        current = char
        count = 1
    parts.append(current)
    return "".join(parts)


def decode(text):
    parts = []
    index = 0
    while index < len(text):
        char = text[index]
        index += 1
        digits = []
        while index < len(text) and text[index].isdigit():
            digits.append(text[index])
            index += 1
        parts.append(char * int("".join(digits) or 1))
    return "".join(parts)
