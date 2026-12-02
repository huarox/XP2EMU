"""One row per osd_line_object_draw (0x1fbafec) call, from an xpp_card_start log.

The run needs: --break 1fbafec --break-r0-bytes 48 --break-peek 1026aef:1
(and --break-from N so the breaks arm late). Usage:
    python osd_objlog.py run.log [--device 1] [--unique]

Columns: instruction count, display device (+0xa7: 0 LCD, 1 EVF, 2 OVF, 3 OVF+ERF),
object address, id (+0x00 halfword), kind (+0x0c word), position x,y (+0x10),
size w,h (+0x18), scale halfwords (+0x34), alpha % and colour #rrggbb (+0x3c a, +0x3d b,
+0x3e g, +0x3f r), and the raw +0x3c..+0x47 bytes.
--unique drops the instruction count and object address and prints each distinct row once
with a count, so the per-frame repeats collapse.
"""
import re
import struct
import sys
from collections import Counter

args = sys.argv[1:]
device = int(args[args.index('--device') + 1]) if '--device' in args else None
unique = '--unique' in args
rows = Counter()
for line in open(args[0], errors='replace'):
    if 'pc 0x1fbafec' not in line:
        continue
    t = line.split()[1]
    r0 = line.split('lr/r0-r3 ')[1].split()[1]
    words = re.search(r'\[r0\] (.*?) \[r1\]', line).group(1).split()
    b = b''.join(struct.pack('<I', int(w, 16)) for w in words)
    a7 = int(re.search(r'peek 0x1026aef=(\w+)', line).group(1), 16)
    if device is not None and a7 != device:
        continue
    h = lambda o: struct.unpack_from('<H', b, o)[0]
    body = (f"dev={a7} id={h(0):#x} kind={struct.unpack_from('<I', b, 0xc)[0]} "
            f"pos=({h(0x10)},{h(0x12)}) size=({h(0x18)},{h(0x1a)}) scale=({h(0x34)},{h(0x36)}) "
            f"alpha={b[0x3c]} rgb=#{b[0x3f]:02x}{b[0x3e]:02x}{b[0x3d]:02x} c3c={b[0x3c:0x48].hex()}")
    if unique:
        rows[body] += 1
    else:
        print(f"{t} obj={r0} {body}")
for body, count in rows.items():
    print(f"{count:4} {body}")
