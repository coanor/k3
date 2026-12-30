"""SDK adapters. Clients can only address keys inside the configured prefix."""

import json
import re
import sys
from contextlib import closing
from urllib.parse import urlsplit
from uuid import uuid4

from .content import Changed, digest, encode, require


def profile(values):
    fields = (
        "name",
        "provider",
        "bucket",
        "endpoint",
        "region",
        "prefix",
        "readonly",
        "path_style",
    )
    p = {key: values[key] for key in fields}
    url = urlsplit(p["endpoint"])
    require(
        url.scheme == "https"
        and url.hostname
        and not url.username
        and not url.password
        and not url.query
        and not url.fragment
        and url.path in ("", "/")
    )
    require(p["provider"] in ("s3", "oss") and 0 < len(p["name"].strip()) <= 80)
    require(re.fullmatch(r"[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]", p["bucket"]))
    require(re.fullmatch(r"[\w-]+", p["region"]))
    p["prefix"] = (p["prefix"].strip("/") or "k3") + "/"
    require(
        all(
            re.fullmatch(r"[\w.-]+", part) and part not in (".", "..")
            for part in p["prefix"][:-1].split("/")
        )
    )
    require(type(p["readonly"]) is bool and type(p["path_style"]) is bool)
    p["ref"] = digest(encode(p))
    return p


def credentials(ref, keys=None):
    # Explicitly exclude plaintext and third-party fallback backends.
    if sys.platform == "darwin":
        from keyring.backends.macOS import Keyring
    elif sys.platform == "win32":
        from keyring.backends.Windows import WinVaultKeyring as Keyring
    else:
        from keyring.backends.SecretService import Keyring
    backend = Keyring()
    if keys:
        backend.set_password("K3 cloud", ref, json.dumps(keys))
    else:
        saved = backend.get_password("K3 cloud", ref)
        return json.loads(saved) if saved else None


class Bucket:
    def __init__(self, p, keys):
        self.prefix = p["prefix"]
        self.bucket = p["bucket"]
        self.readonly = p["readonly"]
        require(keys and all(keys) and len(keys) == 2)
        if p["provider"] == "s3":
            import boto3
            from botocore.config import Config

            self.oss = None
            config = Config(
                s3={"addressing_style": "path" if p["path_style"] else "virtual"},
                request_checksum_calculation="when_required",
                connect_timeout=8,
                read_timeout=45,
                retries={"max_attempts": 2},
            )
            self.client = boto3.session.Session().client(
                "s3",
                endpoint_url=p["endpoint"],
                region_name=p["region"],
                config=config,
                aws_access_key_id=keys[0],
                aws_secret_access_key=keys[1],
            )
        else:
            import alibabacloud_oss_v2 as oss

            self.oss = oss
            config = oss.config.load_default()
            config.region = p["region"]
            config.endpoint = p["endpoint"]
            config.credentials_provider = oss.credentials.StaticCredentialsProvider(*keys)
            config.connect_timeout = 8
            config.readwrite_timeout = 45
            config.enabled_redirect = False
            self.client = oss.Client(config)

    def keys(self, prefix):
        full = self.prefix + prefix
        if self.oss:
            token = None
            while True:
                result = self.client.list_objects_v2(
                    self.oss.ListObjectsV2Request(
                        bucket=self.bucket, prefix=full, continuation_token=token
                    )
                )
                for entry in result.contents or []:
                    require(entry.key.startswith(full))
                    yield entry.key[len(self.prefix) :]
                if not result.is_truncated:
                    return
                token = result.next_continuation_token
                require(token)
        else:
            pages = self.client.get_paginator("list_objects_v2")
            for page in pages.paginate(Bucket=self.bucket, Prefix=full):
                for entry in page.get("Contents", []):
                    require(entry["Key"].startswith(full))
                    yield entry["Key"][len(self.prefix) :]

    def read(self, key, limit):
        if self.oss:
            stream = self.client.get_object(
                self.oss.GetObjectRequest(bucket=self.bucket, key=self.prefix + key)
            ).body
        else:
            stream = self.client.get_object(Bucket=self.bucket, Key=self.prefix + key)["Body"]
        with closing(stream):
            if self.oss:
                data = bytearray()
                for chunk in stream.iter_bytes():
                    require(len(data) + len(chunk) <= limit)
                    data.extend(chunk)
                return bytes(data)
            data = stream.read(limit + 1)
        require(len(data) <= limit)
        return data

    def create(self, key, value):
        if self.readonly:
            raise PermissionError()
        try:
            if self.oss:
                self.client.put_object(
                    self.oss.PutObjectRequest(
                        bucket=self.bucket, key=self.prefix + key, body=value, forbid_overwrite=True
                    )
                )
            else:
                self.client.put_object(
                    Bucket=self.bucket, Key=self.prefix + key, Body=value, IfNoneMatch="*"
                )
        except Exception as error:
            if self.oss and isinstance(error, self.oss.exceptions.OperationError):
                status = getattr(error.unwrap(), "status_code", None)
            else:
                status = (
                    getattr(error, "response", {}).get("ResponseMetadata", {}).get("HTTPStatusCode")
                )
            if status in (409, 412):
                raise Changed() from error
            raise

    def delete(self, key):
        if self.readonly:
            raise PermissionError()
        if self.oss:
            self.client.delete_object(
                self.oss.DeleteObjectRequest(bucket=self.bucket, key=self.prefix + key)
            )
        else:
            self.client.delete_object(Bucket=self.bucket, Key=self.prefix + key)

    def test(self):
        first = next(self.keys("projects/"), None)
        if self.readonly:
            if first:
                self.read(first, 16 << 20)
            return
        key = "probe/" + str(uuid4())
        self.create(key, b"K3")
        try:
            require(self.read(key, 4) == b"K3")
            try:
                self.create(key, b"error")
            except Changed:
                return
            raise ValueError("Conditional writes unavailable")
        finally:
            self.delete(key)
