#!/usr/bin/env python3
"""Structural validation for rustudio-windows-x64.zip on any build host.

The full install/uninstall test lives in test-package.ps1 and runs on Windows.
This check verifies the ZIP layout, bundled files, and that rustudio.exe is a
real x86_64 PE executable with an embedded icon resource group.
"""
import pathlib
import struct
import sys
import zipfile

EXPECTED_TOP = 'rustudio-windows-x64'
REQUIRED_FILES = [
    'rustudio.exe',
    'api-dump.json',
    'LICENSE',
    'README.md',
    'install.ps1',
    'install.cmd',
    'uninstall.cmd',
]


def rva_to_offset(exe, rva, sections):
    for virtual_address, virtual_size, raw_pointer, raw_size in sections:
        span = max(virtual_size, raw_size)
        if virtual_address <= rva < virtual_address + span:
            delta = rva - virtual_address
            if delta >= raw_size:
                raise AssertionError(f'RVA 0x{rva:x} is not backed by file data')
            return raw_pointer + delta
    raise AssertionError(f'RVA 0x{rva:x} is outside every PE section')


def read_directory_entries(exe, resource_offset, directory_offset):
    offset = resource_offset + directory_offset
    named, ids = struct.unpack_from('<HH', exe, offset + 12)
    entries = []
    for index in range(named + ids):
        entry_offset = offset + 16 + index * 8
        name, target = struct.unpack_from('<II', exe, entry_offset)
        entries.append((name, target & 0x80000000 != 0, target & 0x7FFFFFFF))
    return entries


def find_resource_id(entries, resource_id):
    for name, is_dir, target in entries:
        if name == resource_id:
            return is_dir, target
    return None, None


def verify_pe(exe):
    assert len(exe) > 0x100, 'rustudio.exe is too small to be a PE executable'
    assert exe[:2] == b'MZ', 'rustudio.exe does not start with an MZ header'
    pe_offset = struct.unpack_from('<I', exe, 0x3C)[0]
    assert exe[pe_offset:pe_offset + 4] == b'PE\0\0', 'rustudio.exe has no PE signature'
    machine, sections_count = struct.unpack_from('<HH', exe, pe_offset + 4)
    assert machine == 0x8664, f'expected an x86_64 PE image, got machine 0x{machine:x}'
    optional_size = struct.unpack_from('<H', exe, pe_offset + 20)[0]
    optional_offset = pe_offset + 24
    magic = struct.unpack_from('<H', exe, optional_offset)[0]
    assert magic == 0x20B, f'expected a PE32+ image, got optional magic 0x{magic:x}'
    data_dirs_count = struct.unpack_from('<I', exe, optional_offset + 108)[0]
    assert data_dirs_count > 2, 'rustudio.exe has no resource data directory'
    resource_rva, resource_size = struct.unpack_from('<II', exe, optional_offset + 112 + 2 * 8)
    assert resource_rva != 0 and resource_size != 0, 'rustudio.exe has an empty resource directory'

    section_offset = optional_offset + optional_size
    sections = []
    for index in range(sections_count):
        entry = section_offset + index * 40
        virtual_size, virtual_address, raw_size, raw_pointer = struct.unpack_from('<IIII', exe, entry + 8)
        sections.append((virtual_address, virtual_size, raw_pointer, raw_size))

    resource_offset = rva_to_offset(exe, resource_rva, sections)
    root_entries = read_directory_entries(exe, resource_offset, 0)
    is_dir, type_offset = find_resource_id(root_entries, 14)  # RT_GROUP_ICON
    assert is_dir and type_offset is not None, 'rustudio.exe has no icon group resource type'
    name_entries = read_directory_entries(exe, resource_offset, type_offset)
    is_dir, lang_offset = find_resource_id(name_entries, 1)
    assert is_dir and lang_offset is not None, 'rustudio.exe has no icon group resource id 1'
    language_entries = read_directory_entries(exe, resource_offset, lang_offset)
    assert language_entries, 'rustudio.exe icon group resource has no data entry'
    data_name, is_data_dir, data_offset = language_entries[0]
    assert not is_data_dir, f'rustudio.exe icon group resource {data_name} has no data leaf'
    data_rva, data_size = struct.unpack_from('<II', exe, resource_offset + data_offset)
    assert data_rva != 0 and data_size > 0, 'rustudio.exe icon group resource is empty'
    rva_to_offset(exe, data_rva, sections)


def main():
    if len(sys.argv) != 2:
        raise SystemExit('usage: test-package.py dist/rustudio-windows-x64.zip')
    archive = pathlib.Path(sys.argv[1])
    repo = pathlib.Path(__file__).resolve().parents[2]
    with zipfile.ZipFile(archive) as bundle:
        names = set(bundle.namelist())
        for name in names:
            parts = pathlib.PurePosixPath(name).parts
            assert parts and parts[0] == EXPECTED_TOP, f'Unexpected ZIP top-level entry: {name}'
            assert '..' not in parts and not name.startswith('/'), f'Unsafe ZIP entry: {name}'
        for filename in REQUIRED_FILES:
            entry = f'{EXPECTED_TOP}/{filename}'
            assert entry in names, f'Missing bundled file: {filename}'
        assert bundle.read(f'{EXPECTED_TOP}/api-dump.json') == (repo / 'api-dump.json').read_bytes(), \
            'Bundled api-dump.json does not match the repository'
        for filename in ['install.ps1', 'install.cmd', 'uninstall.cmd']:
            bundled = bundle.read(f'{EXPECTED_TOP}/{filename}')
            expected = (repo / 'tools/windows' / filename).read_bytes()
            assert bundled == expected, f'Bundled {filename} does not match tools/windows/{filename}'
        plugins_dir = repo / 'plugins'
        if plugins_dir.is_dir():
            plugin_entries = [name for name in names if name.startswith(f'{EXPECTED_TOP}/plugins/')]
            assert plugin_entries, 'Repository has plugins/ but the ZIP does not bundle them'
            assert f'{EXPECTED_TOP}/plugins/9SliceEditor/init.server.luau' in names, \
                'Missing bundled plugins/9SliceEditor/init.server.luau'
        exe = bundle.read(f'{EXPECTED_TOP}/rustudio.exe')
        verify_pe(exe)
    print(f'PASS: {archive.name} layout, PE x86_64 image, icon resource and bundled files')


if __name__ == '__main__':
    main()
