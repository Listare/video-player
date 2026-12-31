"""Tiny synthetic PGS display set and linear RGB monitor profile for media tests."""
import ctypes as c
from ctypes.util import find_library
import struct
import sys
from pathlib import Path

folder = Path(sys.argv[1])
with (folder / "bitmap.sup").open("wb") as out:
    def segment(kind, data):
        data = bytes.fromhex(data)
        out.write(struct.pack(">2sIIBH", b"PG", 9000, 0, kind, len(data)))
        out.write(data)

    # One white 2x2 object at (10, 12) on a 64x48 canvas.
    segment(0x16, "0040 0030 10 0000 80 00 00 01 0000 00 00 000a 000c")
    segment(0x17, "01 00 000a 000c 0002 0002")
    segment(0x14, "00 00 01 eb 80 80 ff")
    segment(0x15, "0000 00 c0 00000c 0002 0002 01010000 01010000")
    segment(0x80, "")

if "--icc" in sys.argv:
    # Keep the sRGB primaries and replace all three transfer curves with gamma 1.
    cms = c.CDLL(find_library("lcms2"))
    cms.cmsCreate_sRGBProfile.restype = c.c_void_p
    profile = c.c_void_p(cms.cmsCreate_sRGBProfile())
    cms.cmsBuildGamma.restype = c.c_void_p
    curve = c.c_void_p(cms.cmsBuildGamma(None, c.c_double(1)))
    for tag in (b"rTRC", b"gTRC", b"bTRC"):
        assert cms.cmsWriteTag(profile, int.from_bytes(tag, "big"), curve)
    assert cms.cmsSaveProfileToFile(profile, bytes(folder / "linear.icc"))
    cms.cmsFreeToneCurve(curve)
    cms.cmsCloseProfile(profile)
