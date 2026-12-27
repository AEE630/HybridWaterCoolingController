from pathlib import Path

Import("env")

product = Path(env.subst("$PROJECT_DIR")).parents[1]
env.Append(CPPPATH=[str(product / "include")])
env.BuildSources("$BUILD_DIR/hwcc_product", str(product / "src"), "+<flow_mt.c>")
