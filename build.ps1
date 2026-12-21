# Compila o ExileCodex em release.
# O LuaJIT embutido (mlua-sys) usa msvcbuild.bat, que falha quando a variável
# NoDefaultCurrentDirectoryInExePath está definida. Ela é removida só deste processo.
Remove-Item Env:NoDefaultCurrentDirectoryInExePath -ErrorAction SilentlyContinue
cargo build --release @args
