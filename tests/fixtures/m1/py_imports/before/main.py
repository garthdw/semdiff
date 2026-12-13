import os
import sys
from typing import List

from .util import helper


def run(paths: List[str]):
    helper(os.getcwd())
    return paths
