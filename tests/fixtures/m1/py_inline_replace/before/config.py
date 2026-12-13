def connect():
    return Client(host="localhost", port=5432, timeout=30)


def other():
    return 1
