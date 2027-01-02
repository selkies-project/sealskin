---
title: Podman
description: Run the server and its sessions on Podman, rootful or rootless, including SteamOS, which ships Podman and no Docker.
---

# Podman

Podman serves Docker's API on a socket of its own, and the server talks to it
the way it talks to Docker: the socket is mounted at `/var/run/docker.sock`
and every session is a container the server starts through it. Three things
differ from Docker, and the server handles the first two itself:

* **Its own container.** Podman marks a container with `/run/.containerenv`
  and keeps its files under `overlay-containers/<id>`, which the server reads
  to tell its own container from another one under the same name.
* **NVIDIA GPUs** are CDI devices. Podman accepts Docker's `nvidia` runtime
  and GPU requests without an error and starts the container without a GPU,
  so under Podman the server asks for `nvidia.com/gpu=<index>` instead. That
  device exists once the host has a CDI spec for its NVIDIA GPUs, which
  `nvidia-ctk` from the `nvidia-container-toolkit` writes:

  ```sh
  sudo nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml
  ```

  The spec names the driver's files by version, so it is written again after
  a driver update, unless the toolkit's `nvidia-cdi-refresh` service does that
  at boot. A launch on a host without one fails with a message naming the
  command. Intel and AMD GPUs need nothing: their render node is passed in as
  under Docker.
* **The network.** The server reaches each session at the session's address on
  the server's own network. Rootful Podman puts a container on its `podman`
  bridge, which sessions join too. Rootless Podman's default, `pasta`, puts it
  on no network another container can join, so a rootless server runs on a
  network made for it; one without logs an error at startup saying so. The
  sessions share the server's network and are not isolated from one another,
  as on Docker by default. `SEALSKIN_SESSION_SUBNETS`, which gives each session
  a network of its own on Docker, does nothing on Podman, and the log warns of
  that at startup ([Architecture](architecture.md)).

## Rootful, with Quadlet

Podman's systemd integration runs the server as a service from two files in
`/etc/containers/systemd`. Enable the socket first, and make the server's two
directories, since Podman, unlike Docker, makes none a volume names:

```sh
sudo systemctl enable --now podman.socket
mkdir -p /path/to/sealskin/config /path/to/sealskin/storage
```

`/etc/containers/systemd/sealskin.network`:

```ini
[Network]
NetworkName=sealskin
```

`/etc/containers/systemd/sealskin.container`:

```ini
[Unit]
Description=SealSkin
Requires=podman.socket
After=podman.socket network-online.target
Wants=network-online.target

[Container]
Image=lscr.io/linuxserver/sealskin:latest
ContainerName=sealskin
HostName=sealskin
Network=sealskin.network
Environment=PUID=1000 PGID=1000 TZ=Etc/UTC
Environment=HOST_URL=sealskin.example.com
Volume=/path/to/sealskin/config:/config
Volume=/path/to/sealskin/storage:/storage
Volume=/run/podman/podman.sock:/var/run/docker.sock
PublishPort=8443:8443
PublishPort=8000:8000

[Service]
Restart=always
# The first start pulls the image.
TimeoutStartSec=900

[Install]
WantedBy=multi-user.target
```

Then `sudo systemctl daemon-reload && sudo systemctl start sealskin`. The
rules [Getting started](start.md#with-docker-compose) gives for the compose
file hold here too: the container keeps its name, `PUID` and `PGID` own
`/config` and `/storage`, and `HOST_URL` goes into the admin configuration
file. The same settings make `podman run`:

```sh
sudo podman network create sealskin
sudo podman run -d --name sealskin --hostname sealskin --network sealskin \
  -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e HOST_URL=sealskin.example.com \
  -v /path/to/sealskin/config:/config -v /path/to/sealskin/storage:/storage \
  -v /run/podman/podman.sock:/var/run/docker.sock \
  -p 8443:8443 -p 8000:8000 lscr.io/linuxserver/sealskin:latest
```

A container run this way holds the socket's file it started with: after
`podman.socket` was restarted, launches fail until `sudo podman restart
sealskin`. It does not start at boot either, unless it is made with
`--restart always` and `podman-restart.service` is enabled. The Quadlet
service does both by itself.

An update of the `podman` package on Debian 13 stops `podman.socket` and does
not start it again, and the Quadlet service stops with it. The sessions go on
running; `sudo systemctl start sealskin` brings the server and the socket
back. A server made by `podman run` needs `sudo systemctl start podman.socket`
before it is restarted.

### SELinux

On a host that enforces SELinux, such as Fedora or RHEL, the label Podman
gives a container keeps it from the socket and the directories mounted into
it, and every session is such a container too. Two changes under `[Container]`
lift that: the label is switched off for the server, and a `:z` at the end of
the lines of its two directories labels them for all containers:

```ini
SecurityLabelDisable=true
Volume=/path/to/sealskin/config:/config:z
Volume=/path/to/sealskin/storage:/storage:z
```

For `podman run` they are `--security-opt label=disable` and the same `:z`.
Without the `:z` the server works, but a session cannot write to its home, and
each launch ends after a minute with "Container failed to become ready in
time." So it does with `:Z`, which keeps the files for one container. The line
of the socket stays as it is: with a `:z` there, systemd can no longer restart
`podman.socket`. The rootless setup needs the same two changes. All of this
was tried on Fedora 45. The `:z` changes the label of every file below the two
directories, so give the server directories of its own, never a home directory
or one of the system's.

## Rootless

A user's own Podman works too, with its socket and a network of its own:

```sh
systemctl --user enable --now podman.socket
mkdir -p ~/sealskin/config ~/sealskin/storage
podman network create sealskin
podman run -d --name sealskin --hostname sealskin --network sealskin \
  -e PUID=1000 -e PGID=1000 -e TZ=Etc/UTC -e HOST_URL=sealskin.example.com \
  -v ~/sealskin/config:/config -v ~/sealskin/storage:/storage \
  -v /run/user/$(id -u)/podman/podman.sock:/var/run/docker.sock \
  -p 8443:8443 -p 8000:8000 lscr.io/linuxserver/sealskin:latest
```

The same pair of files under `~/.config/containers/systemd` runs it as a user
service, with the socket at `%t/podman/podman.sock` and
`WantedBy=default.target`, since a user's systemd has no `multi-user.target`
and would not start it by itself; `systemctl --user` controls it, and
`loginctl enable-linger` keeps the user's services running when no one is
signed in. Without it the server and its sessions end when the user signs out,
those of `podman run` too. Three limits come with running rootless:

* The applications of a rootless session run under one of the user's
  subordinate IDs, so they can use a GPU only where the render node is open to
  everyone; that the user is in the `render` group does not help. SteamOS and
  Fedora open it to all; on other GPU hosts the rootful setup is the one known
  to work.
* The files the server and its sessions write are owned by the user's
  subordinate IDs, so the user removes them with `podman unshare rm -rf`.
* When a session on a [VPN](vpn.md) ends, the server leaves that session's
  network, and Podman cuts the connections open on the server's published
  ports at that moment: the other sessions' streams connect again, and the
  request that stopped the session may be answered with an error though it is
  gone. Rootful Podman does not.

## SteamOS

SteamOS ships Podman and no Docker. The rootless setup above keeps all its
files under `/home`, which an update of the system keeps. As a user service it
starts 90 seconds late there: it waits for the system's `network-online.target`,
which nothing on SteamOS starts.

The rootful setup takes two more files, since SteamOS's root filesystem is
read-only and replaced on each update, and of the changes in `/etc` an update
keeps only those its own list names. The socket's enablement is on that list,
the Quadlet files are not. Both setups were tried on SteamOS 3.9.10 in a
virtual machine, with an update to it. The two files:

* `/etc/atomic-update.conf.d/sealskin.conf` adds the files to the list:

  ```
  /etc/containers/systemd/*
  /etc/containers/storage.rootful.conf.d/*
  ```

* Podman keeps its images and containers under `/var` by default, a partition
  of 256 MB there, too small for them.
  `/etc/containers/storage.rootful.conf.d/home.conf`, which only root's Podman
  reads, moves them to `/home`:

  ```ini
  [storage]
  driver = "overlay"
  graphroot = "/home/.containers/storage"
  runroot = "/run/containers/storage"
  ```

  In `/etc/containers/storage.conf` the same lines would keep a user's own
  Podman from starting. Podman 5, which SteamOS 3.8 ships, does not read the
  other file: there `/etc/containers/storage.conf` is the place, with
  `/etc/containers/storage.conf` added to the list above.
* `/config` and `/storage` are directories under `/home`.

The render node of the APU is open to all on SteamOS, so a rootless server
there gives its sessions the GPU as well.
