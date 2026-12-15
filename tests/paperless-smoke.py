#!/usr/bin/env python3
"""Run with the packaged Python environment inside a disposable Paperless guest."""
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import zipfile

import requests
from PIL import Image, ImageDraw, ImageFont

assert Path('/run/paperless-disposable-test').is_file(), 'disposable fixture marker required'
identity = json.loads(subprocess.check_output(['/run/current-system/sw/bin/service-enroll', 'identity']))
assert identity['project'] == 'test' or (
    identity == {'project': 'prod', 'name': 'deploy-fixture'}
    and Path('/run/paperless-synthetic-hostlab').is_file()
), 'test project or the explicitly marked synthetic nested-host fixture only'
manage = '/run/current-system/sw/bin/paperless-manage'
assert Path('/persist/secrets/paperless.env').is_file()
for path in ('/persist/secrets', '/persist/secrets/paperless.env'):
    result = subprocess.run(['/run/current-system/sw/bin/sudo', '-u', 'paperless', '/run/current-system/sw/bin/test', '-w', path], check=False)
    assert result.returncode != 0, 'the application must not replace its root-managed environment file'
addresses = subprocess.check_output(['/run/current-system/sw/bin/hostname', '-I'], text=True).split()
bridge_address = next(address for address in addresses if ':' not in address and not address.startswith('100.'))
for port in (8000, 3000, 9998, 5432, 6379):
    try:
        with socket.create_connection((bridge_address, port), timeout=2):
            raise AssertionError(f'backend port {port} exposed on the bridge')
    except OSError:
        pass
print('PASS: no application or backend ingress on the bridge')


def django(code):
    return subprocess.check_output([manage, 'shell', '-c', code], text=True).strip().splitlines()[-1]


def manifest():
    return {
        str(p.relative_to('/persist-data/media')): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in Path('/persist-data/media/documents/originals').rglob('*') if p.is_file()
    }


def wait_documents(session, count):
    for _ in range(180):
        response = session.get('http://127.0.0.1:8000/api/documents/', timeout=10)
        response.raise_for_status()
        data = response.json()
        if data['count'] == count:
            return data['results']
        time.sleep(2)
    raise AssertionError('documents were not consumed')


session = requests.Session()
for _ in range(60):
    try:
        if requests.get('http://127.0.0.1:8000/api/documents/', timeout=3).status_code in (401, 403):
            break
    except requests.RequestException:
        pass
    time.sleep(1)
else:
    raise AssertionError('authenticated API did not become ready')
# A separate synthetic user/token; never use production credentials.
django("from django.contrib.auth import get_user_model; get_user_model().objects.get_or_create(username='paperless-fixture', defaults={'is_staff': True, 'is_superuser': True}) ; print('ready')")
token = django("from rest_framework.authtoken.models import Token; from django.contrib.auth import get_user_model; print(Token.objects.get_or_create(user=get_user_model().objects.get(username='paperless-fixture'))[0].key)")
session.headers['Authorization'] = 'Token ' + token
assert requests.get('http://127.0.0.1:8000/api/documents/', timeout=10).status_code in (401, 403)
proof = Path('/persist/paperless-test-proof.json')
mode = sys.argv[1]
assert mode in ('seed', 'verify', 'extend')
if mode in ('seed', 'extend'):
    extending = mode == 'extend'
    assert proof.exists() == extending
    before = json.loads(proof.read_text()) if extending else {'files': {}, 'ids': []}
    expected_count = len(before['ids']) + 3
    assert session.get('http://127.0.0.1:8000/api/documents/', timeout=10).json()['count'] == len(before['ids'])
    suffix = ' after upgrade' if extending else ''
    # A born-digital PDF with an actual text layer.
    lines = ['Digital invoice English Rechnung Deutsch 2026' + suffix] + ['This invoice contains a complete selectable text layer for reliable archival and search.'] * 8
    stream = b'BT /F1 12 Tf 50 760 Td 24 TL ' + b' '.join(b'(' + line.encode() + b') Tj T*' for line in lines) + b' ET'
    objects = [b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>', b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>', b'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>', b'<< /Length ' + str(len(stream)).encode() + b' >>\nstream\n' + stream + b'\nendstream']
    pdf = b'%PDF-1.4\n'
    offsets = [0]
    for i, obj in enumerate(objects, 1):
        offsets.append(len(pdf))
        pdf += f'{i} 0 obj\n'.encode() + obj + b'\nendobj\n'
    xref = len(pdf)
    pdf += b'xref\n0 6\n0000000000 65535 f \n' + b''.join(f'{offset:010} 00000 n \n'.encode() for offset in offsets[1:])
    pdf += f'trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n'.encode()
    response = session.post('http://127.0.0.1:8000/api/documents/post_document/', files={'document': ('digital.pdf', pdf, 'application/pdf')}, timeout=30)
    response.raise_for_status()
    consume = Path('/persist-data/consume')
    # Image-only scan: exercise the actual OCR stack and both language packs.
    image = Image.new('RGB', (1800, 1200), 'white')
    fontpath = next(Path('/run/current-system/sw/share/fonts').rglob('DejaVuSans.ttf'), None)
    if fontpath is None:
        fontpath = Path(subprocess.check_output(['/run/current-system/sw/bin/fc-match', '-f', '%{file}', 'sans'], text=True))
    draw = ImageDraw.Draw(image)
    draw.text((100, 180), 'Scanned invoice\nRechnung Deutsch English\nBetrag 123 Euro' + suffix, fill='black', font=ImageFont.truetype(str(fontpath), 64), spacing=30)
    image.save('/tmp/paperless-scan.png', dpi=(300, 300))
    os.chmod('/tmp/paperless-scan.png', 0o644)
    subprocess.run(['/run/current-system/sw/bin/cp', '/tmp/paperless-scan.png', str(consume / 'scan.png')], check=True)
    # A minimal LibreOffice document, converted through Tika + Gotenberg.
    with zipfile.ZipFile('/tmp/paperless-office.odt', 'w') as archive:
        archive.writestr('mimetype', 'application/vnd.oasis.opendocument.text', compress_type=zipfile.ZIP_STORED)
        archive.writestr('content.xml', '<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:text><text:p>LibreOffice Rechnung English document' + suffix + '</text:p></office:text></office:body></office:document-content>')
        archive.writestr('META-INF/manifest.xml', '<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.text"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>')
    os.chmod('/tmp/paperless-office.odt', 0o644)
    subprocess.run(['/run/current-system/sw/bin/cp', '/tmp/paperless-office.odt', str(consume / 'office.odt')], check=True)
    documents = wait_documents(session, expected_count)
    for doc in documents:
        assert doc['content'].strip(), doc
        if doc['original_file_name'] == 'digital.pdf':
            assert 'Digital invoice' in doc['content']
            assert not doc['archived_file_name']
        else:
            assert doc['archived_file_name'], doc
    # Exercise the actual packaged parser across the configured export profiles.
    # These calls catch conversion API changes without creating more documents.
    assert django("""
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import pikepdf
from paperless.models import OutputTypeChoices
from paperless.parsers.tika import TikaDocumentParser
profiles = (
    (OutputTypeChoices.PDF_A, '2'),
    (OutputTypeChoices.PDF_A1, '2'),
    (OutputTypeChoices.PDF_A2, '2'),
    (OutputTypeChoices.PDF_A3, '3'),
    (OutputTypeChoices.PDF, None),
)
for output, part in profiles:
    with patch('paperless.parsers.tika.OutputTypeConfig', return_value=SimpleNamespace(output_type=output)):
        with TikaDocumentParser() as parser:
            document = Path('/tmp/paperless-office.odt')
            mime = 'application/vnd.oasis.opendocument.text'
            parser.parse(document, mime)
            assert 'LibreOffice Rechnung English document' in parser.get_text()
            assert parser.extract_metadata(document, mime)
            assert parser.get_page_count(document, mime) == 1
            with pikepdf.open(parser.get_archive_path()) as pdf:
                assert pdf.open_metadata().get('pdfaid:part') == part
print('profiles verified')
""") == 'profiles verified'
    print('PASS: Tika metadata and Gotenberg PDF/A-2, PDF/A-3 and plain PDF profiles')
    for _ in range(30):
        indexed = session.get('http://127.0.0.1:8000/api/documents/', params={'query': 'Rechnung'}, timeout=10).json()['count']
        if indexed == expected_count and not list(consume.iterdir()):
            break
        time.sleep(1)
    else:
        raise AssertionError('search indexing or removal of successfully consumed inputs did not finish')
    after = {'files': manifest(), 'ids': sorted(doc['id'] for doc in documents)}
    assert set(before['ids']).issubset(after['ids'])
    assert all(after['files'].get(path) == digest for path, digest in before['files'].items())
    proof.write_text(json.dumps(after))
    Path('/root/paperless-root-only').write_text('must disappear on rebuild')
    print('PASS: authentication, digital text extraction, German/English OCR, ODT conversion, search and consume removal')
else:
    before = json.loads(proof.read_text())
    documents = wait_documents(session, len(before['ids']))
    assert sorted(doc['id'] for doc in documents) == before['ids']
    assert manifest() == before['files']
    search = session.get('http://127.0.0.1:8000/api/documents/', params={'query': 'Rechnung'}, timeout=10)
    search.raise_for_status()
    assert sorted(doc['id'] for doc in search.json()['results']) == before['ids'], 'existing documents missing from upgraded search index'
    assert not Path('/root/paperless-root-only').exists()
    print('PASS: persisted database, documents, ownership and authentication survive root replacement')
for doc in documents:
    download = session.get(f"http://127.0.0.1:8000/api/documents/{doc['id']}/download/", params={'original': 'true'}, timeout=20)
    download.raise_for_status()
    assert hashlib.sha256(download.content).hexdigest() in manifest().values()
# Revoke the fixture token and confirm it no longer works.
django("from rest_framework.authtoken.models import Token; Token.objects.filter(user__username='paperless-fixture').delete(); print('revoked')")
assert session.get('http://127.0.0.1:8000/api/documents/', timeout=10).status_code in (401, 403)
print('PASS: token revocation')
