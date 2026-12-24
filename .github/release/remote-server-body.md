The remote server binaries of WuIDE.

A WuIDE client that connects to a machine over SSH or WSL downloads the matching `wu-remote-server-<os>-<arch>.gz` from this release and runs it on the remote machine. The editor itself, and the client that talks to these servers, is published in the IDE release of the same version. Both releases are built from the same commit, so the editor and the remote server of one version always match.

These archives are not installers. The client downloads the archive that matches the operating system and the architecture of the remote machine and unpacks it there.
