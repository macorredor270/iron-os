# Runs unchanged in bash and zsh.
add() { echo $(($1 + $2)); }
total=0
for i in 1 2 3 4; do total=$(add "$total" "$i"); done
case "$total" in 10) echo "SHELL-MATH-OK" ;; esac
echo "one two" | while read -r a b; do echo "SHELL-PIPE-$b"; done
echo "SHELL-REDIR-OK" >/tmp/shell-test && read -r line </tmp/shell-test && echo "$line"
(exit 7) || echo "SHELL-STATUS-$?"
true &
wait $! && echo "SHELL-JOB-OK"
uname="$(/bin/uname)" && echo "SHELL-EXEC-$uname"
echo "SHELL-END"
