#!/usr/bin/env python3
"""Compatibility entry point for the original RSHELL smoke test."""

import os
from pathlib import Path
import sys

if __name__ == "__main__":
    lab = Path(__file__).with_name("ui-lab")
    os.execv(lab, [str(lab), "smoke", *sys.argv[1:]])
