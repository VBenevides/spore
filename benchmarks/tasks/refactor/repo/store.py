_USERS = {1: {"name": "Ada"}, 2: {"name": "Lin"}}


def fetch_user_record(user_id: int) -> dict:
    return dict(_USERS[user_id])
