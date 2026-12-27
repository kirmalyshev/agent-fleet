"""Takes the megabytes it is told, page by page, and holds them for a moment."""
import sys
import time

held = []
for _ in range(int(sys.argv[1]) // 100):
    block = bytearray(100 << 20)
    block[::4096] = b"1" * len(block[::4096])
    held.append(block)
print("held all of it")
time.sleep(5)
