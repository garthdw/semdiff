import os

DEBUG = False
RETRIES = 3
NAME = "app"
TIMEOUT = 30


def timeout():
    return TIMEOUT


if __name__ == "__main__":
    print(timeout())
