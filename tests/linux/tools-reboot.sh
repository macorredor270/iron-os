# Second boot of the tools test, same disk: nothing is installed again.
instalar --lista | grep -q openssh-gnu && echo KEPT-LIST-OK
/mnt/iron/local/bin/ssh-gnu -V && echo KEPT-RUN-OK
instalar --lista | grep -q curl-gnu || echo KEPT-REMOVED-OK
instalar --repo list | grep -q /tmp/repo && [ -e /mnt/iron/claves/repo.pub ] && echo KEPT-CONFIG-OK
echo REBOOT-TEST-END
