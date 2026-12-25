# The app itself only builds on macOS. This image is a small SSH server for testing it.
FROM alpine:3.22
RUN apk add --no-cache openssh-server openssh-sftp-server bash zsh
COPY dev/ssh-server.sh /usr/local/bin/ssh-server
EXPOSE 22
ENTRYPOINT ["sh", "/usr/local/bin/ssh-server"]
