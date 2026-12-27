# firmware/rp2040-bypass/scripts/post_build.py
"""Post-build script for RP2040 bypass firmware: prints binary sizes and output paths.

NOTE (2026-10-10): NOT wired. `platformio.ini` has no `extra_scripts` line, so this never runs
during `pio run`; it is protocol-agnostic (ELF/UF2 paths + `arm-none-eabi-size -B`, no frame
knowledge), so it stays with the trunk rather than moving to the inert variant. To enable it:
`extra_scripts = post:scripts/post_build.py`.
"""
import os
import shutil
import subprocess

Import("env")

def _find_tool(env, tool_name):
    tool = env.subst(f"${tool_name.upper()}")
    if tool and os.path.exists(tool):
        return tool
    which_tool = env.WhereIs(tool_name) or shutil.which(tool_name)
    if which_tool:
        return which_tool
    home_dir = os.path.expanduser("~")
    candidate_dirs = [
        os.path.join(home_dir, ".platformio", "packages", "toolchain-gccarmnoneeabi", "bin"),
        os.path.join(home_dir, ".platformio", "packages", "toolchain-rp2040-earlephilhower", "bin"),
    ]
    for d in candidate_dirs:
        candidate = os.path.join(d, tool_name if os.name != "nt" else f"{tool_name}.exe")
        if os.path.exists(candidate):
            return candidate
    return tool_name

def post_build_action(source, target, env):
    elf_file = str(target[0])
    if not os.path.exists(elf_file):
        return

    uf2_file = os.path.splitext(elf_file)[0] + ".uf2"

    print("================== RP2040 BYPASS FIRMWARE OUTPUTS ==================")
    print(f" ELF File: {os.path.abspath(elf_file)}")
    if os.path.exists(uf2_file):
        print(f" UF2 File: {os.path.abspath(uf2_file)}")
    print("====================================================================")

    size_tool = _find_tool(env, "arm-none-eabi-size")
    try:
        res = subprocess.run([size_tool, "-B", elf_file], capture_output=True, text=True)
        if res.returncode == 0:
            print(res.stdout)
    except Exception:
        pass

env.AddPostAction("$BUILD_DIR/${PROGNAME}.elf", post_build_action)
