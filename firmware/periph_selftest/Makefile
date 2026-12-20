########################################################################
# periph_selftest: self-test firmware for devkit-mpc5744p that reports
# eTimer_0, STM_0, FCCU, CRC_0 and DMA_0 on header pins, for
# examples/periph_selftest.yaml.
#
# Startup, linker script and console come from the QEMU e200 fork's
# tests/e200 (QEMU_SRC); the e200 LLVM toolchain builds a VLE image for
# the e200z4251n3.
#
#   make                  - Build periph_selftest.elf
#   make format           - Check formatting with clang-format (fails if
#                           a file is not formatted; FORMAT_FIX=1 rewrites)
#   make lint             - cppcheck with the MISRA addon
#   make clean            - Remove build artifacts
########################################################################

QEMU_SRC ?= /tun/projects/qemu-e200-merge
LLVM_BIN ?= /opt/e200-toolchain/lib/llvm/bin
CC := $(LLVM_BIN)/clang
CLANG_FORMAT ?= clang-format
CPPCHECK ?= cppcheck

E200_TESTS := $(QEMU_SRC)/tests/e200
BUILD := build

TARGET_FLAGS := --target=powerpc-unknown-eabi -mcpu=e200z4251n3 -mvle \
                -Wno-missing-multilib
# Debug symbols kept; -O1 leaves them usable in lldb.
CFLAGS := $(TARGET_FLAGS) -std=c89 -pedantic -O1 -g -ffreestanding \
          -fno-builtin -fno-pic -Wall -Wextra -Werror
# The fork's own sources are GNU C, built with their own flags.
FORK_CFLAGS := $(TARGET_FLAGS) -O2 -g -ffreestanding -fno-builtin -fno-pic
LDFLAGS := $(TARGET_FLAGS) -fuse-ld=lld -nostdlib -static \
           -T $(E200_TESTS)/devkit.ld

SRC := periph_selftest.c
OBJS := $(BUILD)/periph_selftest.o $(BUILD)/devkit_crt0.o \
        $(BUILD)/devkit_lib.o

.PHONY: all format lint clean

all: $(BUILD)/periph_selftest.elf

$(BUILD):
	mkdir -p $@

$(BUILD)/periph_selftest.o: periph_selftest.c | $(BUILD)
	$(CC) $(CFLAGS) -c $< -o $@

$(BUILD)/devkit_crt0.o: $(E200_TESTS)/devkit_crt0.S | $(BUILD)
	$(CC) $(FORK_CFLAGS) -c $< -o $@

$(BUILD)/devkit_lib.o: $(E200_TESTS)/devkit_lib.c | $(BUILD)
	$(CC) $(FORK_CFLAGS) -c $< -o $@

$(BUILD)/periph_selftest.elf: $(OBJS)
	$(CC) $(LDFLAGS) $(OBJS) -o $@

format:
ifeq ($(FORMAT_FIX),1)
	$(CLANG_FORMAT) -i $(SRC)
else
	$(CLANG_FORMAT) --dry-run --Werror $(SRC)
endif

lint:
	$(CPPCHECK) --addon=misra --std=c89 --error-exitcode=1 \
	  --suppress=missingIncludeSystem $(SRC)

clean:
	rm -rf $(BUILD)
