# `profile.py <bundle id> <out.plist>`: finds or makes the App Store provisioning profile of the
# app for the distribution certificate this Mac holds, installs it, and writes what signing needs
# to <out.plist>. It never makes or revokes a certificate. Prints no id and no name.
import base64, json, os, plistlib, re, subprocess, sys, time, urllib.error, urllib.request

bundle, out = sys.argv[1:]
home = os.path.expanduser('~/.appstoreconnect')
env = dict(re.findall(r'^\s*(?:export\s+)?(KEY_ID|ISSUER_ID)=["\']?([^"\'\s]+)', open(f'{home}/agent-fleet-phone.env').read(), re.M))
key = f"{home}/private_keys/AuthKey_{env['KEY_ID']}.p8"
b64 = lambda b: base64.urlsafe_b64encode(b).rstrip(b'=').decode()


def token():
    now = int(time.time())
    head = {'alg': 'ES256', 'kid': env['KEY_ID'], 'typ': 'JWT'}
    claims = {'iss': env['ISSUER_ID'], 'iat': now, 'exp': now + 300, 'aud': 'appstoreconnect-v1'}
    body = '.'.join(b64(json.dumps(part).encode()) for part in (head, claims))
    der = subprocess.run(['openssl', 'dgst', '-sha256', '-sign', key], input=body.encode(), capture_output=True, check=True).stdout
    # The signature's two numbers, out of DER, as 32 bytes each.
    at, raw = 2 if der[1] < 128 else 3, b''
    for _ in range(2):
        length = der[at + 1]
        raw += int.from_bytes(der[at + 2:at + 2 + length], 'big').to_bytes(32, 'big')
        at += 2 + length
    return body + '.' + b64(raw)


def call(path, data=None):
    request = urllib.request.Request('https://api.appstoreconnect.apple.com' + path, data=data and json.dumps(data).encode(), headers={'Authorization': 'Bearer ' + token(), 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as e:
        sys.exit(f"profile: {path.split('?')[0]}: {e.code} {[x.get('code') for x in json.load(e).get('errors', [])]}")


def run(*command):
    return subprocess.run(command, capture_output=True, check=True).stdout


# The identities with a private key here, and their certificates.
identities = re.findall(r'\) ([0-9A-F]{40}) "((?:Apple|iPhone) Distribution)', run('security', 'find-identity', '-v', '-p', 'codesigning').decode())
if len(identities) != 1:
    sys.exit(f'profile: {len(identities)} distribution identities on this Mac, not one')
sha1, kind = identities[0]
pems = run('security', 'find-certificate', '-a', '-c', kind, '-Z', '-p').decode()
pem = re.search(rf'SHA-1 hash: {sha1}\n.*?-----BEGIN CERTIFICATE-----(.*?)-----END CERTIFICATE-----', pems, re.S).group(1)
der = base64.b64decode(pem)
certificates = [c['id'] for c in call('/v1/certificates?limit=200')['data'] if base64.b64decode(c['attributes']['certificateContent']) == der]
if not certificates:
    sys.exit("profile: this Mac's distribution certificate is not one of the key's team")

ids = [b['id'] for b in call(f'/v1/bundleIds?filter[identifier]={bundle}')['data'] if b['attributes']['identifier'] == bundle]
if not ids:
    sys.exit('profile: the App ID is not registered')
name = 'agent-fleet phone App Store'
found = [p for p in call(f'/v1/bundleIds/{ids[0]}/profiles?limit=50')['data'] if p['attributes']['name'] == name and p['attributes']['profileState'] == 'ACTIVE']
if found:
    profile = found[0]
else:
    profile = call('/v1/profiles', {'data': {'type': 'profiles', 'attributes': {'name': name, 'profileType': 'IOS_APP_STORE'}, 'relationships': {
        'bundleId': {'data': {'type': 'bundleIds', 'id': ids[0]}},
        'certificates': {'data': [{'type': 'certificates', 'id': certificates[0]}]}}}})['data']
content = base64.b64decode(profile['attributes']['profileContent'])
folder = os.path.expanduser('~/Library/Developer/Xcode/UserData/Provisioning Profiles')
os.makedirs(folder, exist_ok=True)
installed = f"{folder}/{profile['attributes']['uuid']}.mobileprovision"
with open(installed, 'wb') as f:
    f.write(content)
team = plistlib.loads(run('security', 'cms', '-D', '-i', installed))['TeamIdentifier'][0]
with open(out, 'wb') as f:
    plistlib.dump({'team': team, 'identity': kind, 'profile': name, 'key': env['KEY_ID'], 'issuer': env['ISSUER_ID'], 'keyPath': key}, f)
print('profile: installed')
