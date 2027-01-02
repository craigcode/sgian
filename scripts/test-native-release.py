#!/usr/bin/env python3
import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET
import zipfile

spec = importlib.util.spec_from_file_location('native_release', Path(__file__).with_name('prepare-native-release.py'))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)

spec = importlib.util.spec_from_file_location('trusted', Path(__file__).with_name('prepare-trusted-signing.py'))
trusted = importlib.util.module_from_spec(spec)
spec.loader.exec_module(trusted)


class SigningTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.package = Path(temp.name) / 'fixture.nupkg'
        self.output = Path(temp.name) / 'verified'
        with zipfile.ZipFile(self.package, 'w') as archive:
            archive.writestr(trusted.DLIB, b'fixture')
            archive.writestr('bin/x64/runtime.json', b'config')
            archive.writestr('bin/x86/Azure.CodeSigning.Dlib.dll', b'unused')
        self.package_hash = hashlib.sha256(self.package.read_bytes()).hexdigest()

    def test_extract_only_pinned_x64_files_into_a_fresh_directory(self):
        with patch.multiple(trusted, PACKAGE_SHA256=self.package_hash,
                            DLIB_SHA256=hashlib.sha256(b'fixture').hexdigest()):
            dll = trusted.prepare(self.package, self.output)
            self.assertEqual(dll.read_bytes(), b'fixture')
            self.assertEqual(dll.with_name('runtime.json').read_bytes(), b'config')
            self.assertFalse((self.output / 'bin/x86').exists())
            with self.assertRaises(FileExistsError):
                trusted.prepare(self.package, self.output)

    def test_reject_wrong_dll_and_corrupt_package_before_extraction(self):
        with patch.object(trusted, 'PACKAGE_SHA256', self.package_hash):
            with self.assertRaisesRegex(ValueError, 'x64 signing DLL'):
                trusted.prepare(self.package, self.output)
            self.assertFalse(self.output.exists())
            self.package.write_bytes(b'corrupt')
            with self.assertRaisesRegex(ValueError, 'package digest'):
                trusted.prepare(self.package, self.output)
            self.assertFalse(self.output.exists())

    def test_release_workflow_protects_certificate_and_verifies_plugin_first(self):
        workflow = (Path(__file__).resolve().parents[1] / '.github/workflows/native-release.yml').read_text()
        self.assertIn('microsoft.artifactsigning.client/1.0.151/microsoft.artifactsigning.client.1.0.151.nupkg', workflow)
        self.assertLess(workflow.index("dotnet-version: '10.0.x'"), workflow.index('python scripts/prepare-trusted-signing.py'))
        apple = workflow.split('Import Developer ID certificate', 1)[1]
        self.assertLess(apple.index('umask 077'), apple.index('certificate.p12'))
        self.assertLess(workflow.index('python scripts/prepare-trusted-signing.py'),
                        workflow.index('SGIAN_TRUSTED_SIGNING_DLIB='))
        self.assertLess(workflow.index('if ($LASTEXITCODE -ne 0 -or -not $dlib)'),
                        workflow.index('SGIAN_TRUSTED_SIGNING_DLIB='))


class NativeReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.source = self.root / 'input'; self.source.mkdir()
        self.output = self.root / 'output'
        self.version = '0.1.0'
        self.mac = self.source / 'Sgian_0.1.0_macos_universal.dmg'; self.mac.write_bytes(b'native mac package')
        self.windows = self.source / 'Sgian_0.1.0_windows_x64.msix'; self.windows.write_bytes(b'native windows package')
        self.linux = self.source / 'Sgian_0.1.0_amd64.AppImage'; self.linux.write_bytes(b'linux package')
        self.deb = self.source / 'sgian_0.1.0_amd64.deb'
        self.deb.write_bytes(b'deb')
        self.signature = self.source / (self.linux.name + '.sig')
        self.signature.write_text('linux-signature')
        self.manifest = self.source / 'SHA256SUMS-linux.txt'
        self.manifest.write_text(''.join(
            f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n'
            for path in (self.deb, self.linux, self.signature)))
        signed = json.loads(subprocess.check_output(['node', '--input-type=module', '-e', '''
import {generateKeyPairSync, sign} from 'node:crypto';
import {readFileSync} from 'node:fs';
const {publicKey, privateKey} = generateKeyPairSync('ed25519');
console.log(JSON.stringify({key: publicKey.export({format:'der',type:'spki'}).subarray(-32).toString('base64'),
signature: sign(null,readFileSync(process.argv[1]),privateKey).toString('base64')}));
''', str(self.mac)], text=True))
        self.key = signed['key']
        self.config = {'version': self.version, 'plugins': {'updater': {'pubkey': 'linux-key'}}}
        def metadata(path, **extra):
            return dict(version=self.version, asset=path.name, sha256=hashlib.sha256(path.read_bytes()).hexdigest(), **extra)
        (self.source / 'macos-package.json').write_text(json.dumps(metadata(self.mac, public_key=self.key)))
        (self.source / 'windows-package.json').write_text(json.dumps(metadata(self.windows, publisher='CN=Sgian Publisher', architecture='x64')))
        rss = ET.Element('rss'); channel=ET.SubElement(rss,'channel'); item=ET.SubElement(channel,'item')
        ET.SubElement(item, release.SPARKLE+'version').text=self.version
        ET.SubElement(item,'enclosure',{'url':f'{release.REPO}/releases/download/v{self.version}/{self.mac.name}',
            'length':str(self.mac.stat().st_size),release.SPARKLE+'edSignature':signed['signature']})
        ET.ElementTree(rss).write(self.source/'appcast.xml')
        self.linux_calls = []

    def prepare(self):
        return release.prepare(self.source, self.output, self.config, self.key,
            linux_verifier=lambda *args: self.linux_calls.append(args))

    def test_complete_native_release_and_update_descriptors(self):
        feed=self.prepare()
        self.assertEqual(list(feed['platforms']), ['linux-x86_64'])
        self.assertEqual(len(self.linux_calls),1)
        installer=ET.parse(self.output/'Sgian.appinstaller').getroot()
        package=installer.find('{http://schemas.microsoft.com/appx/appinstaller/2018}MainPackage')
        self.assertEqual(package.get('Publisher'),'CN=Sgian Publisher')
        self.assertEqual(package.get('Version'),'0.1.0.0')
        launch=installer.find('.//{http://schemas.microsoft.com/appx/appinstaller/2018}OnLaunch')
        self.assertNotIn('ShowPrompt', launch.attrib)
        self.assertNotIn('UpdateBlocksActivation', launch.attrib)
        self.assertIn('Sgian.appinstaller',(self.output/'SHA256SUMS.txt').read_text())

    def test_changed_linux_artifact_prevents_staging(self):
        for asset in (self.deb, self.linux, self.signature):
            with self.subTest(asset=asset.name):
                data = asset.read_bytes()
                asset.write_bytes(data + b'changed')
                with self.assertRaisesRegex(ValueError, 'checksum manifest'):
                    self.prepare()
                self.assertFalse(self.output.exists())
                asset.write_bytes(data)

    def test_linux_manifest_requires_each_exact_name_once(self):
        lines = self.manifest.read_text().splitlines(keepends=True)
        for entries in (lines[1:], lines + lines[:1], [lines[0].replace('amd64', 'arm64')] + lines[1:]):
            self.manifest.write_text(''.join(entries))
            with self.assertRaisesRegex(ValueError, 'checksum manifest'):
                self.prepare()
            self.assertFalse(self.output.exists())
        self.manifest.unlink()
        with self.assertRaisesRegex(ValueError, 'Missing release asset'):
            self.prepare()
        self.assertFalse(self.output.exists())

    def test_unexpected_package_name_fails_even_with_matching_manifest(self):
        other = self.deb.with_name('sgian_0.1.0_other_amd64.deb')
        self.manifest.write_text(self.manifest.read_text().replace(self.deb.name, other.name))
        self.deb.rename(other)
        with self.assertRaisesRegex(ValueError, 'Unexpected Linux package'):
            self.prepare()
        self.assertFalse(self.output.exists())

    def test_missing_windows_package_prevents_any_output(self):
        self.windows.unlink()
        with self.assertRaises(ValueError): self.prepare()
        self.assertFalse(self.output.exists())

    def test_tampered_mac_is_rejected_even_with_updated_checksum(self):
        self.mac.write_bytes(b'malicious mac file!')
        path=self.source/'macos-package.json'; metadata=json.loads(path.read_text())
        metadata['sha256']=hashlib.sha256(self.mac.read_bytes()).hexdigest(); path.write_text(json.dumps(metadata))
        tree=ET.parse(self.source/'appcast.xml'); tree.find('./channel/item/enclosure').set('length',str(self.mac.stat().st_size)); tree.write(self.source/'appcast.xml')
        with self.assertRaises(subprocess.CalledProcessError): self.prepare()
        self.assertFalse(self.output.exists())

    def test_wrong_trusted_key_is_rejected(self):
        self.key=base64.b64encode(bytes(32)).decode()
        with self.assertRaises(ValueError): self.prepare()
        self.assertFalse(self.output.exists())

    def test_duplicate_and_missing_signature_are_rejected(self):
        duplicate=self.source/'nested'; duplicate.mkdir(); (duplicate/self.mac.name).write_bytes(self.mac.read_bytes())
        with self.assertRaises(ValueError): self.prepare()
        (duplicate/self.mac.name).unlink()
        (self.source/(self.linux.name+'.sig')).unlink()
        with self.assertRaises(ValueError): self.prepare()
        self.assertFalse(self.output.exists())

    def test_stale_version_and_foreign_download_are_rejected(self):
        self.config['version']='0.2.0'
        with self.assertRaises(ValueError): self.prepare()
        self.config['version']='0.1.0'
        tree=ET.parse(self.source/'appcast.xml'); tree.find('./channel/item/enclosure').set('url','https://example.com/untrusted.dmg'); tree.write(self.source/'appcast.xml')
        with self.assertRaises(ValueError): self.prepare()
        self.assertFalse(self.output.exists())


if __name__ == '__main__': unittest.main()
