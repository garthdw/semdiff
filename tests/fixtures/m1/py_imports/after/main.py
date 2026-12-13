import os
import sys
from typing import Dict, List

from .util import helper, other


def run(paths: List[str]):
    helper(os.getcwd())
    return paths
