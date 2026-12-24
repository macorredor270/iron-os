set total 0
for i in 1 2 3 4
    set total (math $total + $i)
end
test $total -eq 10; and echo SHELL-MATH-OK
echo "one two" | read -l a b; and echo SHELL-PIPE-$b
echo SHELL-REDIR-OK >/tmp/shell-test; and read -l line </tmp/shell-test; and echo $line
sh -c 'exit 7'; or echo SHELL-STATUS-$status
/bin/true &
wait; and echo SHELL-JOB-OK
echo SHELL-EXEC-(/bin/uname)
echo SHELL-END
