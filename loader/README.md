[![DOI](https://zenodo.org/badge/228644911.svg)](https://doi.org/10.5281/zenodo.14640796)

# The Hermit Loader

This project is a bootloader to run the [Hermit kernel](https://github.com/hermitcore/kernel) in different environments.

## Requirements

* [`rustup`](https://www.rust-lang.org/tools/install)

### UEFI Boot in x86-64 QEMU

As QEMU does not include a UEFI implementation, you have to download the Open Virtual Machine Firmware (OVMF) UEFI implementation separately.
You can download prebuilt OVMF images from [rust-osdev/ovmf-prebuilt](https://github.com/rust-osdev/ovmf-prebuilt).

## Building

From the repository root:

```bash
cargo xtask loader build --target <TARGET> --release
```

With `<TARGET>` being either `x86_64-linux`, `x86_64-multiboot`, `x86_64-uefi`, `aarch64-elf`, `aarch64-linux`, `aarch64_be-elf`, or `riscv64-sbi`.
The `aarch64_be-elf` target requires a nightly toolchain with the `rust-src` component.

Afterwards, the loader is located in `loader/target/release`.

## Running

### x86-64

On x86-64 Linux with KVM, you can boot Hermit like this:

```bash
qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -smp 1 \
    -m 128M \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -display none -serial stdio \
    -kernel <LOADER> \
    -initrd <APP>
```

#### UEFI Boot

When using UEFI, you can boot Hermit in a similar way:

```bash
qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -smp 1 \
    -m 512M \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -display none -serial stdio \
    -drive if=pflash,format=raw,readonly=on,file=<OVMF_CODE.fd> \
    -drive if=pflash,format=raw,readonly=on,file=<OVMF_VARS.fd> \
    -kernel <LOADER> \
    -initrd <APP>
```

This is possible thanks to a build-time transformation of the loader, applied when building using `xtask`. 
If this transformation breaks, or if you are not building with `xtask`, you can instead make use of an EFI system partition.
Refer to a [previous version](https://github.com/hermit-os/loader/blob/4ba86e4048ce770b8584727f8fc0f1f8f1b7f510/README.md#uefi-boot) of this file for precise instructions.

#### No KVM

If you want to emulate x86-64 instead of using KVM, omit `-enable-kvm` and set the CPU explicitly to a model of your choice, for example `-cpu Skylake-Client`.

#### Benchmarking

If you want to benchmark Hermit, make sure to enable the _invariant TSC_ (`invtsc`) feature by setting `-cpu host,migratable=no,+invtsc,enforce`.

#### Providing Arguments

Unikernel arguments can be provided like this:

```bash
qemu-system-x86_64 ... \
    -append "[KERNEL_ARGS] [--] [APP_ARGS]"
```

### AArch64

On AArch64, the base command is as follows:

```bash
qemu-system-aarch64 \
                  -machine virt,gic-version=3 \
                  -cpu cortex-a76 \
                  -smp 1 \
                  -m 512M  \
                  -semihosting \
                  -display none -serial stdio \
                  -kernel <LOADER> \
                  -device guest-loader,addr=0x48000000,initrd=<APP>
```

### Firecracker

The `x86_64-linux` and `aarch64-linux` loaders can be booted with [Firecracker] on a host of the same architecture with KVM.
Firecracker provides neither PCI nor ACPI, so the application has to be built without the `pci` and `acpi` features of the kernel.

[Firecracker]: https://github.com/firecracker-microvm/firecracker

Create a configuration file `vm_config.json`:

```json
{
  "boot-source": {
    "kernel_image_path": "<LOADER>",
    "initrd_path": "<APP>",
    "boot_args": "console=ttyS0"
  },
  "drives": [],
  "machine-config": {
    "vcpu_count": 1,
    "mem_size_mib": 256,
    "smt": false
  }
}
```

On AArch64, Firecracker only creates the serial device if `boot_args` contains `console=`.
Without it, Hermit runs without any output.

Then start Firecracker:

```bash
firecracker --no-api --config-file vm_config.json
```

### 64-bit RISC-V

For 64-bit RISC-V, we need a recent version of [OpenSBI] (lp64 `fw_jump.bin`).

[OpenSBI]: https://github.com/riscv-software-src/opensbi

The QEMU base command is as follows:

```bash
qemu-system-riscv64 \
    -machine virt \
    -cpu rv64 \
    -smp 1 \
    -m 128M \
    -display none -serial stdio \
    -bios share/opensbi/lp64/generic/firmware/fw_jump.bin
    -kernel <LOADER>
    -initrd <APP> 
```

### Debugging

You can use QEMU to debug the loaded Hermit images:

1.  Start your Hermit image normally.

    Look for the following line:

    ```log
    [LOADER][INFO] Loading kernel to <START>..<END> (len = <LEN> B)
    ```

    We need to know `<START>` to tell GDB later where the program is loaded.

2.  Add `-S -s` to your QEMU command.

    `-S` makes QEMU start with a stopped CPU, which can be started explicitly.
    `-s` is a shorthand for `-gdb tcp::1234` for accepting GDB connections.

3.  Start GDB without arguments.

    You should use the `rust-gdb` or `rust-gdbgui` wrappers for Rust's pretty printing.
    Both respect the `RUST_GDB` environment variable for cross-debugging (e.g., `aarch64-elf-gdb`).

4.  Connect to QEMU.

    ```gdb
    target remote :1234
    ```

5.  Load the Hermit image to the correct address.

    We can now tell GDB where the Hermit image will be located:

    ```gdb
    symbol-file -o <START> <IMAGE_PATH>
    ```

6.  Debug away!

    You can now add breakpoints and start execution:
    
    ```gdb
    b hermit::boot_processor_main
    c
    ```

    For fast iteration times, consider creating a [`.gdbinit`](https://sourceware.org/gdb/onlinedocs/gdb/gdbinit-man.html).


### Using QEMU as microvm

QEMU provides the [microvm virtual platform], which is a minimalist machine type without PCI nor ACPI support.
Microvms have a smaller memory footprint and a faster boot time.

[microvm virtual platform]: https://qemu.readthedocs.io/en/latest/system/i386/microvm.html

To use this VM type, PCI and ACPI support have to be disabled for your app (using `no-default-features`).

```bash
qemu-system-x86_64 ... \
    -M microvm,x-option-roms=off,pit=off,pic=off,rtc=on,auto-kernel-cmdline=off,acpi=off \
    -nodefaults -no-user-config \
    -append "-freq 2800"
```

Depending on the virtualized processor, the processor frequency has to be passed as kernel argument (`-freq`, in MHz).

### Network support

To enable an Ethernet device, we have to set up a tap device on the host system.
The following commands establish the tap device `tap10` on Linux:

```bash
ip tuntap add tap10 mode tap
ip addr add 10.0.5.1/24 broadcast 10.0.5.255 dev tap10
ip link set dev tap10 up
echo 1 > /proc/sys/net/ipv4/conf/tap10/proxy_arp
```

If you want Hermit to be accessible from outside the host, you have to enable IP forwarding:
```bash
sysctl -w net.ipv4.ip_forward=1
```

You need to enable the `tcp` feature of the kernel.

The network configuration can be set via environment variables during compile time.
By default, it is:

```bash
HERMIT_IP="10.0.5.3"
HERMIT_GATEWAY="10.0.5.1"
HERMIT_MASK="255.255.255.0"
```

Currently, Hermit only supports [Virtio]:

[Virtio]: https://www.redhat.com/en/blog/introduction-virtio-networking-and-vhost-net

```bash
qemu-system-x86_64 ... \
    -netdev tap,id=net0,ifname=tap10,script=no,downscript=no,vhost=on \
    -device virtio-net-pci,netdev=net0,disable-legacy=on
```

You can now access the files in `SHARED_DIRECTORY` under the virtiofs tag like `/myfs/testfile`.

## License

Licensed under either of

* Apache License, Version 2.0, ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
* MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
