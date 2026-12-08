%global debug_package %{nil}
%global __os_install_post %{nil}

Name:           kazeterm
Version:        %{pkg_version}
Release:        1
Summary:        Pure-Rust GPU-accelerated terminal and SSH/SFTP manager
License:        MIT OR Apache-2.0
URL:            https://github.com/Ning0v0/KazeTerm
BuildArch:      %{pkg_arch}

%description
KazeTerm is a 100% pure-Rust, GPU-accelerated cross-platform terminal emulator
and SSH/SFTP/Serial/Telnet workspace manager powered by GPUI.

%install
rm -rf %{buildroot}
install -Dm755 "%{bin_path}" "%{buildroot}/usr/bin/kazeterm"
install -Dm644 "%{desktop_path}" "%{buildroot}/usr/share/applications/kazeterm.desktop"
install -Dm644 "%{icon_path}" "%{buildroot}/usr/share/icons/hicolor/scalable/apps/kazeterm.svg"

%files
/usr/bin/kazeterm
/usr/share/applications/kazeterm.desktop
/usr/share/icons/hicolor/scalable/apps/kazeterm.svg
