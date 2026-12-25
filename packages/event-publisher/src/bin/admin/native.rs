//! librdkafka administration operations that rust-rdkafka does not expose.
//! All requests own their arguments through submission, use a private reply
//! queue and copy results before dropping the owning event.
use super::{Acl, Admin, Result, Users};
use rdkafka_sys::{
    rd_kafka_AclOperation_t::*, rd_kafka_AclPermissionType_t::*,
    rd_kafka_AlterConfigOpType_t::RD_KAFKA_ALTER_CONFIG_OP_TYPE_SET,
    rd_kafka_ResourcePatternType_t::*, rd_kafka_ResourceType_t::*,
    rd_kafka_ScramMechanism_t::RD_KAFKA_SCRAM_MECHANISM_SHA_512 as SHA512,
    rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR as OK, *,
};
use std::{
    collections::BTreeSet,
    ffi::{c_char, CStr, CString},
    ptr::{null, null_mut},
};

// These handles are opaque owned objects, distinct from borrowed reply rows.
struct Handle<T>(*mut T, unsafe extern "C" fn(*mut T));
impl<T> Handle<T> {
    unsafe fn new(ptr: *mut T, destroy: unsafe extern "C" fn(*mut T)) -> Result<Self> {
        if ptr.is_null() {
            return Err("Kafka admin allocation failed or timed out".into());
        }
        Ok(Self(ptr, destroy))
    }
}
impl<T> Drop for Handle<T> {
    fn drop(&mut self) {
        // SAFETY: new requires a single owned object with its matching destructor.
        unsafe { (self.1)(self.0) }
    }
}

type Event = Handle<rd_kafka_event_t>;
impl Event {
    fn request(
        client: &Admin,
        submit: impl FnOnce(*mut rd_kafka_t, *mut rd_kafka_queue_t),
    ) -> Result<Self> {
        let broker = client.inner().native_ptr();
        // SAFETY: client outlives the request and the event owns its reply.
        unsafe {
            let queue = Handle::new(rd_kafka_queue_new(broker), rd_kafka_queue_destroy)?;
            submit(broker, queue.0);
            let event = Handle::new(rd_kafka_queue_poll(queue.0, 10000), rd_kafka_event_destroy)?;
            let error = rd_kafka_event_error(event.0);
            if error != OK {
                return Err(format!("Kafka administration request failed: {error:?}").into());
            }
            Ok(event)
        }
    }

    // SAFETY: select and rows must describe the same reply kind. The returned
    // non-null pointers are borrowed only until the event is dropped.
    unsafe fn rows<T>(
        &self,
        select: unsafe extern "C" fn(*mut rd_kafka_event_t) -> *const rd_kafka_event_t,
        rows: unsafe extern "C" fn(*const rd_kafka_event_t, *mut usize) -> *mut *const T,
    ) -> Result<&[*const T]> {
        let reply = select(self.0);
        if reply.is_null() {
            return Err("Unexpected Kafka admin reply".into());
        }
        let mut count = 0;
        let ptr = rows(reply, &mut count);
        if count == 0 {
            return Ok(&[]);
        }
        if ptr.is_null() {
            return Err("Missing Kafka response data".into());
        }
        let result = std::slice::from_raw_parts(ptr, count);
        if result.iter().any(|item| item.is_null()) {
            return Err("Incomplete Kafka response".into());
        }
        Ok(result)
    }
}

unsafe fn text(ptr: *const c_char) -> Result<String> {
    if ptr.is_null() {
        return Err("Missing Kafka name".into());
    }
    Ok(CStr::from_ptr(ptr).to_str()?.to_owned())
}

// SCRAM responses can carry a non-null object with NO_ERROR. Borrow the
// row's error only while its owning reply is alive.
unsafe fn successful(error: *const rd_kafka_error_t) -> bool {
    error.is_null() || rd_kafka_error_code(error) == OK
}

#[test]
fn per_row_success_may_have_an_error_object() {
    // SAFETY: each test error lives through its check and is freed exactly once.
    unsafe {
        assert!(successful(null()));
        for code in [OK, rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_INVALID_REQUEST] {
            let error =
                Handle::new(rd_kafka_error_new(code, null()), rd_kafka_error_destroy).unwrap();
            assert_eq!(successful(error.0), code == OK);
        }
    }
}

pub(super) fn credentials(client: &Admin) -> Result<Users> {
    // SAFETY: null user list requests all users. Every borrowed credential is
    // read while its reply is alive and only after validating its count.
    unsafe {
        let event = Event::request(client, |rk, q| {
            rd_kafka_DescribeUserScramCredentials(rk, null_mut(), 0, null(), q)
        })?;
        let mut users = Users::new();
        for &row in event.rows(
            rd_kafka_event_DescribeUserScramCredentials_result,
            rd_kafka_DescribeUserScramCredentials_result_descriptions,
        )? {
            if !successful(rd_kafka_UserScramCredentialsDescription_error(row))
                || rd_kafka_UserScramCredentialsDescription_scramcredentialinfo_count(row) != 1
            {
                return Err("Unexpected Kafka credential set".into());
            }
            let info = rd_kafka_UserScramCredentialsDescription_scramcredentialinfo(row, 0);
            if info.is_null()
                || rd_kafka_ScramCredentialInfo_mechanism(info) != SHA512
                || rd_kafka_ScramCredentialInfo_iterations(info) < 8192
            {
                return Err("Unexpected Kafka credential parameters".into());
            }
            let user = text(rd_kafka_UserScramCredentialsDescription_user(row))?;
            super::identity(&user)?;
            users.insert(user);
        }
        Ok(users)
    }
}

pub(super) fn set_password(client: &Admin, user: &str, password: &str) -> Result<()> {
    let name = CString::new(user)?;
    // SAFETY: caller supplies a nonempty byte slice. Null salt asks the
    // broker library to generate one. It copies both username and password.
    unsafe {
        let mut change = Handle::new(
            rd_kafka_UserScramCredentialUpsertion_new(
                name.as_ptr(),
                SHA512,
                8192,
                password.as_ptr(),
                password.len(),
                null(),
                0,
            ),
            rd_kafka_UserScramCredentialAlteration_destroy,
        )?;
        let event = Event::request(client, |rk, q| {
            rd_kafka_AlterUserScramCredentials(rk, &mut change.0, 1, null(), q)
        })?;
        let rows = event.rows(
            rd_kafka_event_AlterUserScramCredentials_result,
            rd_kafka_AlterUserScramCredentials_result_responses,
        )?;
        if rows.len() != 1
            || !successful(rd_kafka_AlterUserScramCredentials_result_response_error(
                rows[0],
            ))
            || text(rd_kafka_AlterUserScramCredentials_result_response_user(
                rows[0],
            ))? != user
        {
            return Err("Kafka password update failed".into());
        }
        Ok(())
    }
}

pub(super) fn acls(client: &Admin) -> Result<BTreeSet<Acl>> {
    // SAFETY: null strings denote a wildcard filter. Decode only complete
    // literal topic grants and never expose event-owned strings to callers.
    unsafe {
        let filter = Handle::new(
            rd_kafka_AclBindingFilter_new(
                RD_KAFKA_RESOURCE_ANY,
                null(),
                RD_KAFKA_RESOURCE_PATTERN_ANY,
                null(),
                null(),
                RD_KAFKA_ACL_OPERATION_ANY,
                RD_KAFKA_ACL_PERMISSION_TYPE_ANY,
                null_mut(),
                0,
            ),
            rd_kafka_AclBinding_destroy,
        )?;
        let event = Event::request(client, |rk, q| {
            rd_kafka_DescribeAcls(rk, filter.0, null(), q)
        })?;
        let mut result = BTreeSet::new();
        for &row in event.rows(
            rd_kafka_event_DescribeAcls_result,
            rd_kafka_DescribeAcls_result_acls,
        )? {
            if !successful(rd_kafka_AclBinding_error(row))
                || rd_kafka_AclBinding_restype(row) != RD_KAFKA_RESOURCE_TOPIC
                || rd_kafka_AclBinding_resource_pattern_type(row)
                    != RD_KAFKA_RESOURCE_PATTERN_LITERAL
                || rd_kafka_AclBinding_permission_type(row) != RD_KAFKA_ACL_PERMISSION_TYPE_ALLOW
                || text(rd_kafka_AclBinding_host(row))? != "*"
            {
                return Err("Unexpected Kafka ACL".into());
            }
            let operation = match rd_kafka_AclBinding_operation(row) {
                RD_KAFKA_ACL_OPERATION_READ => 'r',
                RD_KAFKA_ACL_OPERATION_WRITE => 'w',
                _ => return Err("Unexpected Kafka operation".into()),
            };
            let user = text(rd_kafka_AclBinding_principal(row))?
                .strip_prefix("User:")
                .ok_or("Unexpected Kafka principal")?
                .to_owned();
            result.insert(Acl {
                topic: text(rd_kafka_AclBinding_name(row))?,
                user,
                operation,
            });
        }
        Ok(result)
    }
}

pub(super) fn change_acls<'a>(
    client: &Admin,
    grants: impl Iterator<Item = &'a Acl>,
    create: bool,
) -> Result<()> {
    // SAFETY: constructors copy strings, and handles own all the bindings
    // referenced by the pointer array until after the request finishes.
    unsafe {
        let mut bindings = Vec::new();
        for grant in grants {
            let principal = CString::new(format!("User:{}", grant.user))?;
            let topic = CString::new(grant.topic.as_str())?;
            let operation = match grant.operation {
                'r' => RD_KAFKA_ACL_OPERATION_READ,
                'w' => RD_KAFKA_ACL_OPERATION_WRITE,
                _ => return Err("Unknown Kafka operation".into()),
            };
            let new = if create {
                rd_kafka_AclBinding_new
            } else {
                rd_kafka_AclBindingFilter_new
            };
            bindings.push(Handle::new(
                new(
                    RD_KAFKA_RESOURCE_TOPIC,
                    topic.as_ptr(),
                    RD_KAFKA_RESOURCE_PATTERN_LITERAL,
                    principal.as_ptr(),
                    c"*".as_ptr(),
                    operation,
                    RD_KAFKA_ACL_PERMISSION_TYPE_ALLOW,
                    null_mut(),
                    0,
                ),
                rd_kafka_AclBinding_destroy,
            )?);
        }
        if bindings.is_empty() {
            return Ok(());
        }
        let mut raw: Vec<_> = bindings.iter().map(|b| b.0).collect();
        let request = if create {
            rd_kafka_CreateAcls
        } else {
            rd_kafka_DeleteAcls
        };
        let event = Event::request(client, |rk, q| {
            request(rk, raw.as_mut_ptr(), raw.len(), null(), q)
        })?;
        let ok = if create {
            let rows = event.rows(
                rd_kafka_event_CreateAcls_result,
                rd_kafka_CreateAcls_result_acls,
            )?;
            rows.len() == raw.len()
                && rows
                    .iter()
                    .all(|&row| successful(rd_kafka_acl_result_error(row)))
        } else {
            let rows = event.rows(
                rd_kafka_event_DeleteAcls_result,
                rd_kafka_DeleteAcls_result_responses,
            )?;
            rows.len() == raw.len()
                && rows
                    .iter()
                    .all(|&row| successful(rd_kafka_DeleteAcls_result_response_error(row)))
        };
        if !ok {
            return Err("Kafka ACL update failed".into());
        }
        Ok(())
    }
}

pub(super) fn configure(client: &Admin, topic: &str, changes: &[(&str, &str)]) -> Result<()> {
    let topic = CString::new(topic)?;
    // SAFETY: each config setter copies its input and returns an owned error
    // on failure. The resource and client stay alive through submission.
    unsafe {
        let mut resource = Handle::new(
            rd_kafka_ConfigResource_new(RD_KAFKA_RESOURCE_TOPIC, topic.as_ptr()),
            rd_kafka_ConfigResource_destroy,
        )?;
        for &(key, value) in changes {
            let key = CString::new(key)?;
            let value = CString::new(value)?;
            let err = rd_kafka_ConfigResource_add_incremental_config(
                resource.0,
                key.as_ptr(),
                RD_KAFKA_ALTER_CONFIG_OP_TYPE_SET,
                value.as_ptr(),
            );
            if !err.is_null() {
                rd_kafka_error_destroy(err);
                return Err("Invalid Kafka topic configuration".into());
            }
        }
        let event = Event::request(client, |rk, q| {
            rd_kafka_IncrementalAlterConfigs(rk, &mut resource.0, 1, null(), q)
        })?;
        let rows = event.rows(
            rd_kafka_event_IncrementalAlterConfigs_result,
            rd_kafka_IncrementalAlterConfigs_result_resources,
        )?;
        if rows.len() != 1 || rd_kafka_ConfigResource_error(rows[0]) != OK {
            return Err("Kafka topic configuration change failed".into());
        }
        Ok(())
    }
}
