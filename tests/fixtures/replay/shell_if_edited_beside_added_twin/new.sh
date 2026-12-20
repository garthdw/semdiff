if [ -z "$dir" ]; then
  cmd="python3.10"
fi
if [ ! -x "$cmd" ]; then
  cmd="python3"
fi
