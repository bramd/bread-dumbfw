# /// script
# requires-python = ">=3.10"
# dependencies = ["hidapi>=0.14"]
# ///
"""Dump what a host sees of a HumanWare display: HID collections, the report
descriptor and the capabilities feature report. Works on Windows, Linux and macOS.

    uv run scripts/probe-hid.py

On Windows the report descriptor is rebuilt from parsed data by hidapi, so it is
equivalent to the device's but not byte-identical."""
import hid

found = [d for d in hid.enumerate()
         if d["vendor_id"] == 0x1C71 or "brailliant" in (d["product_string"] or "").lower()]
if not found:
    raise SystemExit("no HumanWare HID device found")

for d in found:
    print(f"{d['vendor_id']:04x}:{d['product_id']:04x} {d['manufacturer_string']!r} {d['product_string']!r}")
    print(f"  interface {d['interface_number']} usage page 0x{d['usage_page']:04x} usage 0x{d['usage']:04x}")
    print(f"  path {d['path']!r}")
    h = hid.device()
    try:
        h.open_path(d["path"])
    except OSError as e:
        print(f"  open failed: {e}")
        continue
    try:
        desc = h.get_report_descriptor()
        print(f"  report descriptor ({len(desc)} bytes): {bytes(desc).hex(' ')}")
    except Exception as e:
        print(f"  report descriptor failed: {e}")
    try:
        caps = bytes(h.get_feature_report(1, 64))
        print(f"  feature report 1 ({len(caps)} bytes): {caps.hex(' ')}")
        print(f"    as text: {caps.decode('latin-1')!r}")
    except Exception as e:
        print(f"  feature report 1 failed: {e}")
    h.close()
