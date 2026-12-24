def chunked(items, size):
    if size <= 0:
        raise ValueError("size must be at least 1")
    return [items[index : index + size] for index in range(0, len(items) - size + 1, size)]
