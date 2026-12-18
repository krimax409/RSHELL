#!/usr/bin/env python3
"""Compatibility entry point for the original RSHELL smoke test."""

import sys

sys.dont_write_bytecode = True
from ui_smoke import main


if __name__ == "__main__":
    sys.exit(main())
