use nyokot::adapters::discord::has_admin_access;
use serenity::all::{Permissions, RoleId, UserId};
use std::collections::HashMap;

fn check(
    user: u64,
    owner: u64,
    member_roles: &[RoleId],
    everyone: RoleId,
    roles: &HashMap<RoleId, Permissions>,
) -> bool {
    has_admin_access(
        UserId::new(user),
        UserId::new(owner),
        member_roles,
        everyone,
        |r| roles.get(&r).copied(),
    )
}

#[test]
fn owner_and_guild_roles_decide_admin_access() {
    let everyone = RoleId::new(10);
    let admin_role = RoleId::new(11);
    let manage_role = RoleId::new(12);
    let plain_role = RoleId::new(13);
    let mut roles = HashMap::new();
    roles.insert(everyone, Permissions::empty());
    roles.insert(admin_role, Permissions::ADMINISTRATOR);
    roles.insert(manage_role, Permissions::MANAGE_GUILD);
    roles.insert(plain_role, Permissions::empty());

    assert!(check(2, 2, &[], everyone, &roles));
    assert!(check(1, 2, &[admin_role], everyone, &roles));
    assert!(check(1, 2, &[manage_role], everyone, &roles));
    assert!(!check(1, 2, &[plain_role], everyone, &roles));
    assert!(!check(1, 2, &[], everyone, &roles));
    assert!(!check(1, 2, &[RoleId::new(99)], RoleId::new(98), &roles));

    let mut everyone_admin = HashMap::new();
    everyone_admin.insert(everyone, Permissions::ADMINISTRATOR);
    assert!(check(1, 2, &[], everyone, &everyone_admin));
}
