# firmware/rp2040-bypass/assert_platform.py
"""Build-time guard for the Oct-8 C trunk configuration of the bypass firmware.

STATUS: not wired. `platformio.ini` has no `extra_scripts` line (its own comment says why), so
nothing runs this file during a build. To wire it:

    extra_scripts = pre:assert_platform.py

What it is for, stated precisely, because the first version got this wrong: the hazard in this
tree is a board/build option that the `raspberrypi` platform silently does not consume, so the
configuration *claims* a fact while the toolchain does something else. The previous revision
asserted `board_build.arduino.earlephilhower_version == "4.3.1"`, a key nothing reads:
platform 1.20.0 pins `framework-arduinopico` by git commit in its own `platform.json`
(`arduino-pico.git#fd65f6d4ab168d4bb181a3709738fe353ac93585`), and `grep -r earlephilhower_version`
over the platform and the framework's build scripts returns nothing. The key was therefore free
decoration, and asserting it produced false assurance (the installed core is 6.1.0, i.e.
package.json version `1.60100.0`). It is now asserted ABSENT instead.

Everything below is checked against what the platform and the sources actually depend on:
`framework-arduinopico/tools/platformio-build.py` is reached only through
`builder/frameworks/arduino/arduino.py`, which branches on
`env.BoardConfig().get("build.core", "arduino")`. That merged board manifest - not the ini string -
is what a silently ignored `board_build.core` would change, so that is what is asserted here.
"""

Import("env")

import os


def _fail(what, expected, actual):
    raise AssertionError("[assert_platform] %s: expected %s, got %r" % (what, expected, actual))


def _as_tokens(value):
    """build_flags may arrive as a string (one line) or a list of strings (folded ini value)."""
    if value is None:
        return []
    if isinstance(value, str):
        return value.split()
    tokens = []
    for item in value:
        tokens.extend(str(item).split())
    return tokens


# 1. The core actually selected, read from the board manifest AFTER PlatformIO has merged the
#    board_build.* overrides into it. "earlephilhower" is what routes the build to
#    framework-arduinopico; anything else lands on the Arduino Mbed core and the TinyUSB
#    tud_cdc_* symbols the C sources call directly are not there.
try:
    board_config = env.BoardConfig()
except Exception as exc:  # pragma: no cover - fail loudly, never silently pass
    _fail("BoardConfig() unavailable at pre: time; the core check cannot be made", "a board", str(exc))

core = board_config.get("build.core", "")
if core != "earlephilhower":
    _fail("build.core (board_build.core, as the platform actually resolves it)",
          "'earlephilhower'", core)

# 2. The USB identity the HIL anchoring resolves. With upload_protocol = picotool the tuple stays
#    0x2E8A:0x000A; switching the uploader or the board rewrites the PID and the host stops finding
#    the port while everything here still prints PASSED.
upload_protocol = env.GetProjectOption("upload_protocol", "")
if upload_protocol != "picotool":
    _fail("upload_protocol", "'picotool'", upload_protocol)

earlephilhower_build = board_config.get("build.arduino.earlephilhower", {}) or {}
usb_vid = str(earlephilhower_build.get("usb_vid", "")).lower()
usb_pid = str(earlephilhower_build.get("usb_pid", "")).lower()
if (usb_vid, usb_pid) != ("0x2e8a", "0x000a"):
    _fail("board manifest usb_vid/usb_pid (0x2E8A:0x000A expected)",
          "('0x2e8a', '0x000a')", (usb_vid, usb_pid))

# 3. The version key that is inert here must stay absent. Its presence does not pin anything; it
#    only makes a config look pinned.
stray_version_key = env.GetProjectOption("board_build.arduino.earlephilhower_version", None)
if stray_version_key is not None:
    _fail("board_build.arduino.earlephilhower_version must not be set - platform 1.20.0 pins "
          "framework-arduinopico by git commit and no code reads this key", "absent",
          stray_version_key)

# 4. The pin that actually fixes the core: an exact platform version. "@src" or a range lets the
#    core move under the build while every other number here still reads as configured.
platform = env.GetProjectOption("platform", "")
if platform != "raspberrypi@1.20.0":
    _fail("platform (exact pin; this is the real core version control)", "'raspberrypi@1.20.0'",
          platform)

board = env.GetProjectOption("board", "")
if board != "rpipico":
    _fail("board", "'rpipico'", board)

framework = env.GetProjectOption("framework", "")
if framework not in ("arduino", ["arduino"]):
    _fail("framework", "'arduino'", framework)

# 5. The build must be compiling THIS tree's C trunk. Comparing the resolved directories against
#    $PROJECT_DIR rather than against a bare "src" is what makes the check mean anything: the
#    inert variant is also called src/, so a basename test passes when the build is repointed at
#    variant-2026-10-09-actuators-only/.
project_dir = env.subst("$PROJECT_DIR")
if not project_dir or "$" in str(project_dir):
    _fail("$PROJECT_DIR defined (needed to tell the trunk's src/ from the variant's)",
          "an absolute path", project_dir)
project_dir = os.path.normcase(os.path.normpath(str(project_dir)))
for var, expected_name in (("PROJECT_SRC_DIR", "src"), ("PROJECT_INCLUDE_DIR", "include")):
    actual = os.path.normcase(os.path.normpath(env.subst("$" + var)))
    expected = os.path.normcase(os.path.normpath(os.path.join(project_dir, expected_name)))
    if actual != expected:
        _fail("$%s (must be the trunk directory next to this platformio.ini; the inert variant "
              "must never be the build target)" % var, expected, actual)

# 6. Flags the sources depend on:
#    - "-std=gnu11": the tree is C (src/*.c); the variant was C++ and configured no such flag.
#    - "-Wall": bypass_dbg_printf() carries __attribute__((format(printf, 1, 2))); without the
#      warning the FAILSAFE line's conversion/argument mismatch is a bench artefact again.
#    - NO "-DUSE_TINYUSB": the core's native USB stack (compiled when USE_TINYUSB is absent) is
#      what provides tud_cdc_* and the 1 ms tud_task() pump main.c's interrupt masking reasons about.
flags = _as_tokens(env.GetProjectOption("build_flags", ""))
for required in ("-std=gnu11", "-Wall"):
    if required not in flags:
        _fail("build_flags contains %s" % required, "present", flags)
for forbidden in ("USE_TINYUSB",):
    if any(forbidden in token for token in flags):
        _fail("build_flags must not define %s" % forbidden, "absent", flags)

# 7. 125 MHz is not taste: the 25 kHz carrier is pwm_set_wrap(4999) at div 1.0
#    (include/hw_actuators.h ACTUATOR_PWM_FREQ_HZ / ACTUATOR_PWM_WRAP / ACTUATOR_PWM_MAX_LEVEL).
f_cpu = env.GetProjectOption("board_build.f_cpu", "")
if not str(f_cpu).startswith("125000000"):
    _fail("board_build.f_cpu (25 kHz PWM wrap 4999 assumes 125 MHz)", "125000000L", f_cpu)

print("[assert_platform] C-trunk platform guard PASSED: core=earlephilhower (resolved from the "
      "board manifest), platform pinned to raspberrypi@1.20.0, board rpipico (USB 0x2E8A:0x000A), "
      "src/include are the C tree, -std=gnu11 -Wall present, no USE_TINYUSB, no "
      "earlephilhower_version key, f_cpu 125 MHz.")
