# Uses the toolchain kept inside this folder, when there is one: `source env.sh`.
_rb_root="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
if [ -d "$_rb_root/.toolchain/cargo" ]; then
  export RUSTUP_HOME="$_rb_root/.toolchain/rustup"
  export CARGO_HOME="$_rb_root/.toolchain/cargo"
  export PATH="$CARGO_HOME/bin:$PATH"
fi
# Links to system libraries whose -dev packages aren't installed.
if [ -d "$_rb_root/.toolchain/lib" ]; then
  export LIBRARY_PATH="$_rb_root/.toolchain/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
fi
unset _rb_root
