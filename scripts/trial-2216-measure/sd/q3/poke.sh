chmod a+r /tmp/q3.sh
setsid sleep 4242 >/dev/null 2>&1 &
echo "-- with no rule"; timeout 40 su - t -c 'sh /tmp/q3.sh own' </dev/null | head -2
mkdir -p /etc/polkit-1/rules.d
cat > /etc/polkit-1/rules.d/50-af.rules <<'R'
polkit.addRule(function(action, subject) {
    if (action.id == "org.freedesktop.systemd1.manage-units" && subject.user == "t" &&
        /^af-[a-z0-9_-]+\.(scope|slice)$/.test(action.lookup("unit"))) return polkit.Result.YES;
});
R
chmod 644 /etc/polkit-1/rules.d/50-af.rules; systemctl restart polkit; sleep 1
echo "-- with the rule"
for s in own foreign aux; do timeout 60 su - t -c "sh /tmp/q3.sh $s" </dev/null; done
echo "  /root/pwned made by the aux unit: $(ls /root/pwned 2>/dev/null || echo no)"
systemctl show extra.service -p LoadState -p ActiveState -p User | tr '\n' ' '; echo
