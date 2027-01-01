# Info: (20270101 - Luphia) FR-OPS-50 Strong reads and single-item conditional commits only.
from hashlib import sha256
import json
import re
import sys
import time

from signing_witness import StoreError, require

TRANSIENT = frozenset(("InternalServerError", "ServiceUnavailable", "ThrottlingException",
                       "ProvisionedThroughputExceededException", "RequestLimitExceeded"))

REGIONS = frozenset(("ap-northeast-1", "ap-northeast-2", "ap-northeast-3"))


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)


def checksum(value):
    return sha256(value.encode("ascii")).hexdigest()


def key(sequence, digest):
    return f"E#{sequence:020d}#{digest}"


def check_table(table, arn, table_id, region):
    require(table["TableArn"] == arn and table["TableId"] == table_id)
    require(table["TableStatus"] == "ACTIVE" and table["MultiRegionConsistency"] == "STRONG")
    require(not table.get("GlobalTableWitnesses"))
    require({region, *(r["RegionName"] for r in table["Replicas"])} == REGIONS)
    require(all(r["ReplicaStatus"] == "ACTIVE" for r in table["Replicas"]))
    require(table["KeySchema"] == [{"AttributeName": "pk", "KeyType": "HASH"},
                                   {"AttributeName": "sk", "KeyType": "RANGE"}])
    require({(a["AttributeName"], a["AttributeType"]) for a in table["AttributeDefinitions"]}
            == {("pk", "S"), ("sk", "S")})


class Dynamo:
    def __init__(self, config):
        import boto3
        from botocore.config import Config
        from botocore.exceptions import (BotoCoreError, ClientError, ConnectionClosedError,
                                         EndpointConnectionError)

        region = config["region"]
        require(region in REGIONS and set(config["table_ids"]) == REGIONS)
        require(re.fullmatch("[0-9]{12}", config["account"]))
        require(re.fullmatch(r"[\w.-]{3,255}", config["table"], re.ASCII))
        require(re.fullmatch("[0-9a-f]{32}", config["deployment"]))
        self.partition = {"S": config["deployment"]}
        self.arn = f'arn:aws:dynamodb:{region}:{config["account"]}:table/{config["table"]}'
        self.client = boto3.client("dynamodb", region_name=region, config=Config(
            connect_timeout=1, read_timeout=2, ignore_configured_endpoint_urls=True,
            retries={"total_max_attempts": 1}))
        self.errors = (BotoCoreError, ClientError)
        self.disconnects = (ConnectionClosedError, EndpointConnectionError)
        table = self.request("describe_table")["Table"]
        check_table(table, self.arn, config["table_ids"][region], region)

    def request(self, method, **kwargs):
        # Info: (20270101 - Luphia) FR-OPS-50 Never retry writes or log SDK responses.
        read = method in ("get_item", "query") and kwargs.get("ConsistentRead") is True
        deadline = time.monotonic() + 0.25
        for attempt in (1, 2):
            try:
                return getattr(self.client, method)(TableName=self.arn, **kwargs)
            except self.errors as err:
                code = getattr(err, "response", {}).get("Error", {}).get("Code")
                transient = isinstance(err, self.disconnects) or code in TRANSIENT
                print("witness store", "read" if read else "other", attempt,
                      "transient" if transient else "denied", file=sys.stderr, flush=True)
                if read and transient and attempt == 1 and time.monotonic() < deadline:
                    continue
                raise StoreError("witness store unavailable or precondition failed") from err

    def item_key(self, sort):
        return {"pk": self.partition, "sk": {"S": sort}}

    def empty(self):
        return not self.request("query", ConsistentRead=True, Limit=1,
                                KeyConditionExpression="pk=:p",
                                ExpressionAttributeValues={":p": self.partition})["Items"]

    def head(self):
        item = self.request("get_item", Key=self.item_key("HEAD"), ConsistentRead=True).get("Item")
        return None if item is None else item["payload"]["S"]

    def commit(self, previous, updated, sort, event):
        record = {**self.item_key(sort), "payload": {"S": event}}
        self.request("put_item", Item=record, ConditionExpression="attribute_not_exists(pk)")
        condition = {"ConditionExpression": "attribute_not_exists(pk)"}
        if previous is not None:
            condition = {"ConditionExpression": "#data=:old",
                         "ExpressionAttributeNames": {"#data": "payload"},
                         "ExpressionAttributeValues": {":old": {"S": previous}}}
        self.request("put_item", Item={**self.item_key("HEAD"), "payload": {"S": updated}},
                     **condition)

    def events(self, first, last):
        # Info: (20270101 - Luphia) FR-OPS-50 Only the reverse path from HEAD has authority.
        query = dict(ConsistentRead=True, ScanIndexForward=False,
                     KeyConditionExpression="pk=:p AND sk BETWEEN :a AND :b",
                     ExpressionAttributeValues={":p": self.partition,
                                                ":a": {"S": key(first, "")},
                                                ":b": {"S": key(last, "~")}})
        while True:
            page = self.request("query", **query)
            for row in page["Items"]:
                yield row["sk"]["S"], row["payload"]["S"]
            if not page.get("LastEvaluatedKey"):
                return
            query["ExclusiveStartKey"] = page["LastEvaluatedKey"]
