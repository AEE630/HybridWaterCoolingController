"""Check the USB reset paths selected by the linker for each v2 product ELF."""

import re
import subprocess

Import("env")


def check_usb_reset_paths(source, target, env):
    objdump = env.WhereIs(env.subst("$OBJDUMP"))
    elf = str(target[0])
    symbols = subprocess.check_output([objdump, "-t", "-C", elf], text=True)
    for callback in ("tud_cdc_line_state_cb", "tud_cdc_line_coding_cb"):
        if not re.search(r"^\w+ g\s+F\s+\S+\s+\w+ " + callback + r"$", symbols, re.M):
            raise RuntimeError(f"v2 USB requires the product's strong {callback}")
    if "SerialUSB::checkSerialReset" in symbols or "_resetd_driver" in symbols:
        raise RuntimeError("Arduino CDC or picotool USB reset handler linked into v2")

    disassembly = subprocess.check_output([objdump, "-d", elf], text=True)
    callers = []
    function = None
    for line in disassembly.splitlines():
        label = re.match(r"^\w+ <(.+)>:$", line)
        if label:
            function = label.group(1)
        elif line.endswith(" <rom_reset_usb_boot>"):
            callers.append(function)
    if callers != ["loop"]:
        raise RuntimeError(f"Expected exactly the controller loop to enter BOOTSEL, found {callers}")


env.AddPostAction(
    "$BUILD_DIR/${PROGNAME}.elf",
    env.VerboseAction(check_usb_reset_paths, "Checking v2 USB reset paths in $TARGET"),
)
