FROM alpine:latest

RUN apk add --no-cache openssh-server openssh-sftp-server python3 \
    && adduser -D -s /bin/sh deploy \
    && echo 'deploy:deploy-e2e-password' | chpasswd \
    && ssh-keygen -A \
    && mkdir -p /home/deploy/app /www \
    && printf 'old-artifact' > /home/deploy/app/app.jar \
    && printf 'old run: LOCAL_DEPLOY_APP_STARTED\n' > /home/deploy/app/application.log \
    && printf 'UP' > /www/health \
    && chown -R deploy:deploy /home/deploy \
    && printf '\nPasswordAuthentication yes\nPermitRootLogin no\n' >> /etc/ssh/sshd_config

EXPOSE 22 8080

CMD ["/bin/sh", "-c", "python3 -m http.server 8080 --bind 0.0.0.0 --directory /www & exec /usr/sbin/sshd -D -e"]
