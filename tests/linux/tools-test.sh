# Runs inside IRON OS: @PORT@ and @SSH@ are the host's web and SSH ports.
web=http://10.0.2.2:@PORT@
mkdir -p /root/.ssh /etc/iron/claves /tmp/repo
cd /tmp

# Own commands, under both names.
printf 'b\na\nb\n' > list
[ "$(sort list | uniq -c | wc -l)" = 2 ] && echo TOOLS-TEXT-OK
[ "$(ordenar list | unicos | contar -l)" = 2 ] && echo TOOLS-NAMES-OK
mkdir -p d/e && cp list d/e/copy && tar -czf d.tgz d && rm d/e/copy && tar -xzf d.tgz &&
    diff list d/e/copy && echo TOOLS-TAR-OK
[ "$(find d -type f | xargs grep -c b)" = 2 ] && echo TOOLS-FIND-OK
ps | grep -q sh && df / | grep -q / && sync && echo TOOLS-SYSTEM-OK

# Own curl.
curl -s -o hello $web/hello && grep -q WEB-HELLO hello && echo CURL-OK
curl -s -f $web/missing > /dev/null; [ $? = 22 ] && echo CURL-404-OK

# Own SSH client.
curl -s -o /root/.ssh/id_ed25519 $web/id && chmod 600 /root/.ssh/id_ed25519
curl -s -o /root/.ssh/known_hosts $web/known_hosts
ssh -p @SSH@ @USER@@10.0.2.2 hello

# Redirect, resume, upload, compression.
curl -s -L $web/moved | grep -q WEB-HELLO && echo REDIRECT-OK
printf WEB- > part && curl -s -C - -o part $web/hello && diff part hello && echo RESUME-OK
printf upload-body > up && curl -s -T up $web/up | grep -q 'PUT-GOT upload-body' && echo PUT-OK
curl -s --compressed $web/packed | grep -q PACKED-HELLO && echo COMPRESSED-OK

# Local port forwarding through the SSH server.
ssh -N -L 8081:127.0.0.1:@PORT@ -p @SSH@ @USER@@10.0.2.2 &
sleep 4
curl -s --max-time 20 http://127.0.0.1:8081/hello | grep -q WEB-HELLO && echo FORWARD-OK
kill $!

# Signed packages with the unmodified curl and OpenSSH.
curl -s -o /etc/iron/claves/repo.pub $web/repo.pub
for f in $(curl -s $web/files); do curl -s -o /tmp/repo/$f $web/$f || echo DOWNLOAD-FAILED; done
instalar --repo add /tmp/repo
instalar curl-gnu && instalar openssh-gnu && echo INSTALL-OK
bin=/mnt/iron/local/bin
$bin/curl-gnu --version
$bin/curl-gnu -s $web/hello
$bin/ssh-gnu -V
$bin/ssh-gnu -o BatchMode=yes -p @SSH@ @USER@@10.0.2.2 original
printf x >> /tmp/repo/indice
instalar curl-gnu || echo TAMPER-REFUSED
instalar --quitar curl-gnu && [ ! -e $bin/curl-gnu ] && echo REMOVE-OK
echo TOOLS-TEST-END
