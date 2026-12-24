CAP = 30


def backoff(attempt):
    if attempt < 1:
        raise ValueError("attempt must be at least 1")
    return 2 ** (attempt - 1)
