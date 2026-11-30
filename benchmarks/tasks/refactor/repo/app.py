from store import fetch_user_record


def user_name(user_id: int) -> str:
    return fetch_user_record(user_id)["name"]


def user_summary(user_id: int) -> str:
    return f"user:{fetch_user_record(user_id)['name']}"
