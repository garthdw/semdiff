import os

DEBUG = True
RETRIES = 3
NAME = "app"
TIMEOUT = 60


def timeout():
    return TIMEOUT


if __name__ == "__main__":
    print(timeout(), DEBUG)
